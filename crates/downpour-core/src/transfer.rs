//! Executes one download: probe, reserve the file, run connections, finish.
//!
//! The controller owns the [`SegmentTable`] and decides when to open another
//! connection. Each worker fetches one segment, writes it at its offset in a
//! pre-allocated `.dppart` file inside the temporary folder, and stops early
//! when a split shrinks its segment. The part file is moved to the destination
//! only after every byte is written.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::{Client, Response};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::category::Categories;
use crate::disk::{self, is_disk_full, NoSpaceCheck, ReservedTargets};
use crate::http::{self, Probe, ScopedContext, TransferError, TransferPlan, Validators};
use crate::limiter::Throttle;
use crate::naming::{first_free_path, ChosenStem, FileName};
use crate::record::{
    part_path, temp_part_path, Destination, DownloadId, DownloadSource, TransferProgress,
};
use crate::segment::{SegmentLayoutError, SegmentTable, SlotId, SplitConfirmation};
use crate::server_message::sent_instead_of_file;
use crate::speed::SpeedMeter;
use crate::store::Store;
use crate::stream::{self, VariantInfo};

/// Segments are never split below this size; extra connections for smaller
/// pieces cost more in handshakes than they save. A slow last piece is handed
/// over by a different rule (see `SegmentTable::assign_next`).
const MIN_SPLIT_BYTES: u64 = 512 * 1024;
const FLUSH_THRESHOLD_BYTES: usize = 512 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const MAX_CONSECUTIVE_SEGMENT_FAILURES: u32 = 8;
const MAX_STREAM_ATTEMPTS: u32 = 3;
const REOPEN_COOLDOWN: Duration = Duration::from_millis(300);
const MAX_NAME_RESERVATION_ATTEMPTS: u32 = 100;

/// Everything the transfer needs to know about the download it executes.
#[derive(Clone, Debug)]
pub struct TransferJob {
    pub id: DownloadId,
    pub url: Url,
    /// Scoped to the address the download was added with, so a
    /// redirect never receives the page's cookies.
    pub context: ScopedContext,
    pub file_name: FileName,
    pub destination: Destination,
    pub target: Option<PathBuf>,
    /// Folder where this transfer keeps its in-progress files when starting
    /// fresh.
    pub temp_dir: PathBuf,
    /// Folder where this download already has in-progress files, if any.
    /// `None` for new downloads or legacy downloads whose `.dppart` lives
    /// beside `target`.
    pub saved_temp_dir: Option<PathBuf>,
    pub progress: TransferProgress,
    pub validators: Validators,
    pub max_connections: usize,
    pub source: DownloadSource,
    /// Category folders as configured when the job started.
    pub categories: Categories,
    /// ffmpeg, found when the job started; streams need it to merge tracks.
    pub ffmpeg: Option<PathBuf>,
    /// The name the user chose for the finished file, which can change while
    /// the job runs.
    pub final_name: FinalName,
}

/// The name a running transfer gives its file when it finishes, shared with
/// the manager so the user can change it meanwhile. Finishing closes it: a
/// name chosen after that is refused, never silently dropped.
#[derive(Clone, Debug)]
pub struct FinalName(Arc<Mutex<FinalNameState>>);

#[derive(Debug)]
enum FinalNameState {
    /// The file is not finished; it takes this stem then, or keeps its own.
    Open(Option<ChosenStem>),
    Closed,
}

impl FinalName {
    pub fn new(chosen: Option<ChosenStem>) -> Self {
        Self(Arc::new(Mutex::new(FinalNameState::Open(chosen))))
    }

    /// Sets the stem the file gets when it finishes. Returns false once the
    /// transfer has already finished its file.
    pub fn choose(&self, stem: ChosenStem) -> bool {
        let mut state = self.state();
        match *state {
            FinalNameState::Open(_) => {
                *state = FinalNameState::Open(Some(stem));
                true
            }
            FinalNameState::Closed => false,
        }
    }

    /// Ends the choice; returns the stem chosen, if any.
    pub(crate) fn close(&self) -> Option<ChosenStem> {
        match std::mem::replace(&mut *self.state(), FinalNameState::Closed) {
            FinalNameState::Open(chosen) => chosen,
            FinalNameState::Closed => None,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FinalNameState> {
        // The state changes in one assignment; a panic cannot leave it half done.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The services one transfer uses.
#[derive(Clone)]
pub struct TransferServices {
    pub client: Client,
    /// This download's speed limit.
    pub throttle: Arc<Throttle>,
    /// Keeps the piece lists of stream downloads.
    pub store: Store,
    /// Destination paths reserved by unfinished downloads.
    pub reserved: ReservedTargets,
}

#[derive(Debug)]
pub enum TransferEvent {
    /// The server answered (or a saved part file was reopened) and bytes will flow.
    Connected {
        file_name: FileName,
        target: PathBuf,
        /// Folder holding the in-progress files, or `None` when resuming a
        /// legacy part file beside `target`.
        temp_dir: Option<PathBuf>,
        validators: Validators,
        progress: TransferProgress,
    },
    Progress {
        progress: TransferProgress,
        bytes_per_second: u64,
        connections: usize,
    },
    /// A stream's manifest was read and this quality chosen.
    StreamChosen {
        variant: Option<VariantInfo>,
    },
    /// Every piece is on disk; ffmpeg is joining the tracks.
    Merging,
    Finished(TransferOutcome),
}

#[derive(Debug)]
pub enum TransferOutcome {
    Completed {
        path: PathBuf,
    },
    /// Stopped by the cancellation token; the last `Progress` is resumable state.
    Stopped,
    Failed {
        reason: String,
    },
    /// The disk is too full; the download can continue once there is room.
    OutOfSpace {
        directory: PathBuf,
        needed_bytes: Option<u64>,
    },
}

impl TransferOutcome {
    /// The outcome for a transfer that stopped on `error` while writing
    /// into `directory`: a full disk means "wait", anything else "failed".
    pub(crate) fn from_error(error: TransferError, directory: &Path) -> TransferOutcome {
        match error {
            TransferError::NoSpace(no_space) => TransferOutcome::OutOfSpace {
                directory: no_space.directory,
                needed_bytes: no_space.needed,
            },
            TransferError::Disk(io) if is_disk_full(&io) => TransferOutcome::OutOfSpace {
                directory: directory.to_path_buf(),
                needed_bytes: None,
            },
            other => TransferOutcome::Failed {
                reason: other.to_string(),
            },
        }
    }
}

/// The folder a target lives in, for space checks and error messages.
pub(crate) fn directory_of(target: &Path) -> &Path {
    target.parent().unwrap_or(Path::new("."))
}

/// Refuses to start writing `needed` bytes into `directory` when they would
/// not fit. When free space cannot be read, the transfer goes ahead and a
/// full disk is still caught by the write itself.
pub(crate) fn check_space(directory: &Path, needed: u64) -> Result<(), TransferError> {
    match disk::ensure_space(directory, needed) {
        Ok(()) => Ok(()),
        Err(NoSpaceCheck::Short(no_space)) => Err(TransferError::NoSpace(no_space)),
        Err(NoSpaceCheck::Unknown(error)) => {
            tracing::warn!(directory = %directory.display(), %error, "cannot read free disk space");
            Ok(())
        }
    }
}

pub type EventSender = mpsc::UnboundedSender<(DownloadId, TransferEvent)>;

pub(crate) struct Events {
    pub(crate) id: DownloadId,
    sender: EventSender,
}

impl Events {
    pub(crate) fn send(&self, event: TransferEvent) {
        // The manager outlives transfers; a closed channel means the app is
        // shutting down and nobody needs the event.
        let _ = self.sender.send((self.id, event));
    }
}

#[derive(Debug, thiserror::Error)]
enum PrepareError {
    #[error(transparent)]
    Transfer(#[from] TransferError),
    #[error("saved progress is inconsistent: {0}")]
    Layout(#[from] SegmentLayoutError),
    /// The folder is carried because the server's name can move the download
    /// to a different category's folder than the job's name would suggest.
    #[error("could not save in {}: {error}", .directory.display())]
    Saving {
        error: TransferError,
        directory: PathBuf,
    },
    #[error("cancelled")]
    Cancelled,
}

/// Runs the download until it completes, fails, or `cancel` fires. Always
/// ends with exactly one [`TransferEvent::Finished`].
pub async fn run_transfer(
    job: TransferJob,
    services: TransferServices,
    cancel: CancellationToken,
    sender: EventSender,
) {
    let events = Events { id: job.id, sender };
    let outcome = match &job.source {
        DownloadSource::File => run_file(&job, &services, &cancel, &events).await,
        DownloadSource::Stream { quality, .. } => {
            stream::download::run(&job, *quality, &services, &cancel, &events).await
        }
    };
    tracing::info!(download = %job.id, ?outcome, "transfer finished");
    events.send(TransferEvent::Finished(outcome));
}

async fn run_file(
    job: &TransferJob,
    services: &TransferServices,
    cancel: &CancellationToken,
    events: &Events,
) -> TransferOutcome {
    match prepare(job, services, cancel, events).await {
        Ok(Prepared::Segmented(run)) => run.drive(cancel, events).await,
        Ok(Prepared::Stream(run)) => run.drive(job, services, cancel, events).await,
        Err(PrepareError::Cancelled) => TransferOutcome::Stopped,
        Err(PrepareError::Saving { error, directory }) => {
            TransferOutcome::from_error(error, &directory)
        }
        Err(PrepareError::Transfer(error)) => {
            let directory = match &job.target {
                Some(target) => directory_of(target).to_path_buf(),
                None => job
                    .destination
                    .directory_for(&job.file_name.value, &job.categories),
            };
            TransferOutcome::from_error(error, &directory)
        }
        Err(error) => TransferOutcome::Failed {
            reason: error.to_string(),
        },
    }
}

enum Prepared {
    Segmented(SegmentedRun),
    Stream(StreamRun),
}

async fn prepare(
    job: &TransferJob,
    services: &TransferServices,
    cancel: &CancellationToken,
    events: &Events,
) -> Result<Prepared, PrepareError> {
    if let Some((resumed, temp_dir)) = reopen_segmented(job, services)? {
        events.send(TransferEvent::Connected {
            file_name: job.file_name.clone(),
            target: resumed.target.clone(),
            temp_dir,
            validators: job.validators.clone(),
            progress: resumed.progress(),
        });
        return Ok(Prepared::Segmented(resumed));
    }

    let probe = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(PrepareError::Cancelled),
        probe = http::probe(&services.client, &job.url, &job.context) => probe?,
    };
    // A file already on disk keeps its name, so the list never shows one name
    // for a file saved under another.
    let file_name = match &job.target {
        Some(_) => job.file_name.clone(),
        None => job
            .file_name
            .after_response(probe.server_file_name.as_deref(), &probe.final_url),
    };
    let target = match &job.target {
        Some(target) => {
            services.reserved.set(job.id, target.clone());
            target.clone()
        }
        None => {
            let directory = job
                .destination
                .directory_for(&file_name.value, &job.categories);
            services
                .reserved
                .reserve(job.id, &directory, &file_name.value)
        }
    };
    let part_file = temp_part_path(&job.temp_dir, job.id);
    let part = match create_part_file(&part_file) {
        Ok(part) => part,
        Err(error) => {
            if job.target.is_none() {
                services.reserved.release(job.id);
            }
            return Err(PrepareError::Saving {
                error,
                directory: job.temp_dir.clone(),
            });
        }
    };

    let Probe {
        response,
        final_url,
        plan,
        validators,
        ..
    } = probe;
    let prepared = match plan {
        TransferPlan::Segmented { size } => {
            // Check destination space first so on a single-volume setup the
            // user sees their download folder; still check the temp folder
            // when it lives on a different volume.
            let space_check = check_space(directory_of(&target), size)
                .and_then(|()| check_space(&job.temp_dir, size));
            if let Err(error) = space_check {
                drop(part);
                discard_part_file(&part_file);
                if job.target.is_none() {
                    services.reserved.release(job.id);
                }
                return Err(error.into());
            }
            if let Err(error) = part.set_len(size) {
                drop(part);
                discard_part_file(&part_file);
                if job.target.is_none() {
                    services.reserved.release(job.id);
                }
                return Err(PrepareError::Saving {
                    error: TransferError::Disk(error),
                    directory: job.temp_dir.clone(),
                });
            }
            Prepared::Segmented(SegmentedRun {
                id: job.id,
                final_name: job.final_name.clone(),
                shared: Arc::new(Shared {
                    table: Mutex::new(SegmentTable::whole_file(size)),
                    part: Arc::new(part),
                    url: final_url,
                    context: job.context.clone(),
                    validators: validators.clone(),
                    services: services.clone(),
                    accepted_connections: AtomicUsize::new(0),
                    address_served: AtomicBool::new(false),
                }),
                part_file,
                target: target.clone(),
                first_response: Some(response),
                max_connections: job.max_connections.max(1),
                server_limit: ServerConnectionLimit::Unknown,
            })
        }
        TransferPlan::Stream { size } => Prepared::Stream(StreamRun {
            part,
            part_file,
            target: target.clone(),
            first_response: Some(response),
            size,
        }),
    };
    let progress = match &prepared {
        Prepared::Segmented(run) => run.progress(),
        Prepared::Stream(run) => TransferProgress::Streamed {
            size: run.size,
            received: 0,
        },
    };
    events.send(TransferEvent::Connected {
        file_name: file_name.saved_as(&target),
        target,
        temp_dir: Some(job.temp_dir.clone()),
        validators,
        progress,
    });
    Ok(prepared)
}

/// Reopens a partially downloaded range-capable file, if one exists.
fn reopen_segmented(
    job: &TransferJob,
    services: &TransferServices,
) -> Result<Option<(SegmentedRun, Option<PathBuf>)>, PrepareError> {
    let (TransferProgress::Segmented { size, segments }, Some(target)) =
        (&job.progress, &job.target)
    else {
        return Ok(None);
    };
    let (part_file, connected_temp_dir) = match &job.saved_temp_dir {
        Some(dir) => (temp_part_path(dir, job.id), Some(dir.clone())),
        // Downloads saved before temp folders existed kept their `.dppart`
        // beside `target`.
        None => (part_path(target), None),
    };
    let part = match OpenOptions::new().read(true).write(true).open(&part_file) {
        Ok(part) => part,
        // The part file is gone: start over through a fresh probe.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            tracing::info!(download = %job.id, "part file is gone; starting over");
            return Ok(None);
        }
        Err(error) => return Err(TransferError::Disk(error).into()),
    };
    let table = SegmentTable::from_saved(*size, segments.clone())?;
    Ok(Some((
        SegmentedRun {
            id: job.id,
            final_name: job.final_name.clone(),
            shared: Arc::new(Shared {
                table: Mutex::new(table),
                part: Arc::new(part),
                url: job.url.clone(),
                context: job.context.clone(),
                validators: job.validators.clone(),
                services: services.clone(),
                accepted_connections: AtomicUsize::new(0),
                address_served: AtomicBool::new(false),
            }),
            part_file,
            target: target.clone(),
            first_response: None,
            max_connections: job.max_connections.max(1),
            server_limit: ServerConnectionLimit::Unknown,
        },
        connected_temp_dir,
    )))
}

/// Removes a temporary part file when a transfer cannot start.
fn discard_part_file(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not remove temporary part file")
        }
    }
}

fn create_part_file(path: &Path) -> Result<File, TransferError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?)
}

/// Checks that the server sent the file and not a message, then moves the
/// part file to its final name: the one the user chose while it downloaded,
/// if any, otherwise `target`'s.
///
/// Runs on a blocking worker so a cross-volume move never stalls other
/// transfers. When the server sent a message, the download's progress is reset
/// so that a retry asks the server again. Callers must not report progress
/// after this.
async fn finish_file_async(
    part_file: PathBuf,
    target: PathBuf,
    final_name: FinalName,
    id: DownloadId,
    reserved: ReservedTargets,
    events: &Events,
) -> Result<PathBuf, TransferError> {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let part_check = part_file.clone();
    let server_message =
        tokio::task::spawn_blocking(move || sent_instead_of_file(&name, &part_check))
            .await
            .map_err(|e| TransferError::Disk(io::Error::other(e)))??;
    if let Some(message) = server_message {
        discard_part_file(&part_file);
        // Every byte counts as received, so a retry would only finish the same
        // message again. Without progress it asks the server anew.
        events.send(TransferEvent::Progress {
            progress: TransferProgress::NotStarted,
            bytes_per_second: 0,
            connections: 0,
        });
        return Err(message.into());
    }
    let chosen = final_name.close();
    finalize_as_async(part_file, target, chosen, id, reserved).await
}

/// Moves the finished `part_file` to `target`'s name on a blocking thread,
/// with the `chosen` stem if any.
pub(crate) async fn finalize_as_async(
    part_file: PathBuf,
    target: PathBuf,
    chosen: Option<ChosenStem>,
    id: DownloadId,
    reserved: ReservedTargets,
) -> Result<PathBuf, TransferError> {
    tokio::task::spawn_blocking(move || finalize_as(&part_file, &target, chosen, id, &reserved))
        .await
        .map_err(|e| TransferError::Disk(io::Error::other(e)))?
}

/// Moves the finished `part_file` to `target`'s name, with the `chosen` stem
/// if any: `target` has the extension the server or the stream's container
/// decided. A file or reservation already there is never replaced; the name
/// is numbered (`clip (1).mp4`) like any duplicate download.
pub(crate) fn finalize_as(
    part_file: &Path,
    target: &Path,
    chosen: Option<ChosenStem>,
    id: DownloadId,
    reserved: &ReservedTargets,
) -> Result<PathBuf, TransferError> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let reserved_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match chosen {
        Some(stem) => stem.named_like(&reserved_name).value,
        None => reserved_name,
    };
    for _ in 0..MAX_NAME_RESERVATION_ATTEMPTS {
        let destination = first_free_path(dir, &name, |path| {
            disk::is_name_taken(path, Some(target)) || reserved.is_taken(path, Some(id))
        });
        match disk::move_without_replacing(part_file, &destination) {
            Ok(()) => {
                reserved.release(id);
                return Ok(destination);
            }
            // Another file arrived there since the check; pick the next name.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free file name for {name} in {}", dir.display()),
    )
    .into())
}

fn write_at(file: &File, mut offset: u64, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        #[cfg(windows)]
        let written = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        #[cfg(unix)]
        let written = std::os::unix::fs::FileExt::write_at(file, bytes, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

pub(crate) async fn write_at_blocking(
    file: Arc<File>,
    offset: u64,
    bytes: Vec<u8>,
) -> io::Result<()> {
    tokio::task::spawn_blocking(move || write_at(&file, offset, &bytes))
        .await
        .map_err(io::Error::other)?
}

struct Shared {
    table: Mutex<SegmentTable>,
    part: Arc<File>,
    url: Url,
    context: ScopedContext,
    validators: Validators,
    services: TransferServices,
    /// Workers whose request the server accepted and that are still running.
    accepted_connections: AtomicUsize,
    /// Whether the address has served this download during this run, which
    /// turns a later refusal from "wrong link" into "too many connections".
    address_served: AtomicBool,
}

/// Counts one accepted connection for as long as its worker runs.
struct AcceptedConnection<'a>(&'a AtomicUsize);

impl Drop for AcceptedConnection<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Shared {
    fn accept_connection(&self) -> AcceptedConnection<'_> {
        self.address_served.store(true, Ordering::Relaxed);
        self.accepted_connections.fetch_add(1, Ordering::Relaxed);
        AcceptedConnection(&self.accepted_connections)
    }

    fn accepted_connections(&self) -> usize {
        self.accepted_connections.load(Ordering::Relaxed)
    }

    fn address_served(&self) -> bool {
        self.address_served.load(Ordering::Relaxed)
    }

    fn table(&self) -> std::sync::MutexGuard<'_, SegmentTable> {
        // A worker panicking mid-update is a bug; the table stays usable
        // because every update is a single field assignment.
        self.table
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct SegmentedRun {
    id: DownloadId,
    shared: Arc<Shared>,
    part_file: PathBuf,
    target: PathBuf,
    final_name: FinalName,
    first_response: Option<Response>,
    max_connections: usize,
    server_limit: ServerConnectionLimit,
}

/// What the controller knows about the server's per-client connection cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerConnectionLimit {
    /// No refusal seen; open up to the configured number of connections.
    Unknown,
    /// The server refused extra connections and `max_connections` was lowered
    /// to what it accepted. A freed slot is reopened only after a cooldown,
    /// because servers notice closed sockets late and would refuse an
    /// immediate replacement.
    Learned { reopen_after: Option<Instant> },
}

impl SegmentedRun {
    fn progress(&self) -> TransferProgress {
        let table = self.shared.table();
        TransferProgress::Segmented {
            size: table.size(),
            segments: table.segments(),
        }
    }

    async fn drive(mut self, cancel: &CancellationToken, events: &Events) -> TransferOutcome {
        let worker_cancel = cancel.child_token();
        let mut workers: JoinSet<(SlotId, Result<(), TransferError>)> = JoinSet::new();
        let mut fatal: Option<TransferError> = None;
        let mut meter = SpeedMeter::default();
        let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);

        loop {
            let stopping = cancel.is_cancelled() || fatal.is_some();
            if !stopping {
                self.open_connections(&mut workers, &worker_cancel);
            }
            if workers.is_empty() && (stopping || self.shared.table().is_complete()) {
                break;
            }

            tokio::select! {
                Some(joined) = workers.join_next() => {
                    let now = Instant::now();
                    match joined {
                        Ok((slot, Ok(()))) => {
                            self.shared.table().release(slot);
                            if let ServerConnectionLimit::Learned { reopen_after } = &mut self.server_limit {
                                *reopen_after = Some(now + REOPEN_COOLDOWN);
                            }
                        }
                        // Servers that cap connections per client refuse the extra ones
                        // while the first keep working. The first refusal teaches the cap;
                        // any later one is retried like other transient errors rather than
                        // shrinking the cap further.
                        Ok((slot, Err(error)))
                            if error.is_connection_limit()
                                && self.server_limit == ServerConnectionLimit::Unknown
                                && self.shared.accepted_connections() > 0 =>
                        {
                            self.shared.table().release(slot);
                            let accepted = self.shared.accepted_connections();
                            tracing::info!(download = %events.id, %error, accepted, "server limits connections");
                            self.max_connections = accepted.min(self.max_connections);
                            self.server_limit = ServerConnectionLimit::Learned { reopen_after: None };
                        }
                        // Some download servers answer an extra connection
                        // with 403 or 404 instead of 429/503, often near the end,
                        // when a finished connection is replaced while the server
                        // still counts the old one. The address works (it served
                        // this run), so this is a cap: fewer connections, and the
                        // range is retried with backoff. Refusals that go on
                        // after MAX_CONSECUTIVE_SEGMENT_FAILURES fail as before.
                        Ok((slot, Err(error))) if error.is_refusal() && self.shared.address_served() => {
                            let failures = self.shared.table().release_after_failure(slot, now);
                            let accepted = self.shared.accepted_connections();
                            if accepted > 0 && accepted < self.max_connections {
                                self.max_connections = accepted;
                                self.server_limit = ServerConnectionLimit::Learned {
                                    reopen_after: Some(now + REOPEN_COOLDOWN),
                                };
                            }
                            tracing::info!(download = %events.id, %error, accepted, failures, "address refused an extra connection; retrying with fewer");
                            if failures >= MAX_CONSECUTIVE_SEGMENT_FAILURES {
                                fatal = Some(error);
                                worker_cancel.cancel();
                            }
                        }
                        Ok((slot, Err(error))) if error.is_transient() => {
                            let failures = self.shared.table().release_after_failure(slot, now);
                            if error.is_connection_limit() {
                                // Expected while a burst of extra connections drains after the cap was learned.
                                tracing::debug!(download = %events.id, %error, failures, "connection refused, will retry");
                            } else {
                                tracing::warn!(download = %events.id, %error, failures, "connection failed, will retry");
                            }
                            if failures >= MAX_CONSECUTIVE_SEGMENT_FAILURES {
                                fatal = Some(error);
                                worker_cancel.cancel();
                            }
                        }
                        Ok((slot, Err(error))) => {
                            self.shared.table().release(slot);
                            fatal.get_or_insert(error);
                            worker_cancel.cancel();
                        }
                        Err(join_error) => {
                            fatal.get_or_insert(TransferError::Disk(io::Error::other(join_error)));
                            worker_cancel.cancel();
                        }
                    }
                }
                _ = ticker.tick() => self.report(&mut meter, workers.len(), events),
                _ = cancel.cancelled(), if !stopping => {}
            }
        }
        self.report(&mut meter, 0, events);

        if let Some(error) = fatal {
            return TransferOutcome::from_error(error, directory_of(&self.part_file));
        }
        if !self.shared.table().is_complete() {
            return TransferOutcome::Stopped;
        }
        if let Err(error) = self.shared.part.sync_all() {
            return TransferOutcome::from_error(
                TransferError::Disk(error),
                directory_of(&self.part_file),
            );
        }
        let reserved = self.shared.services.reserved.clone();
        // Every worker has exited, so this drops the last handle to the part
        // file; Windows refuses to rename open files.
        drop(self.shared);
        let destination_dir = directory_of(&self.target).to_path_buf();
        match finish_file_async(
            self.part_file,
            self.target,
            self.final_name,
            self.id,
            reserved,
            events,
        )
        .await
        {
            Ok(path) => TransferOutcome::Completed { path },
            Err(error) => TransferOutcome::from_error(error, &destination_dir),
        }
    }

    fn open_connections(
        &mut self,
        workers: &mut JoinSet<(SlotId, Result<(), TransferError>)>,
        cancel: &CancellationToken,
    ) {
        if let ServerConnectionLimit::Learned {
            reopen_after: Some(at),
        } = self.server_limit
        {
            if Instant::now() < at {
                return;
            }
        }
        while workers.len() < self.max_connections {
            let Some(slot) = self
                .shared
                .table()
                .assign_next(Instant::now(), MIN_SPLIT_BYTES)
            else {
                return;
            };
            let shared = Arc::clone(&self.shared);
            let first_response = self.first_response.take();
            let cancel = cancel.clone();
            workers.spawn(async move {
                (
                    slot,
                    fetch_segment(shared, slot, first_response, cancel).await,
                )
            });
        }
    }

    fn report(&self, meter: &mut SpeedMeter, connections: usize, events: &Events) {
        let progress = self.progress();
        meter.record(Instant::now(), progress.received_bytes());
        events.send(TransferEvent::Progress {
            progress,
            bytes_per_second: meter.bytes_per_second(),
            connections,
        });
    }
}

/// Downloads one segment until it is fully claimed, the stream ends, or the
/// worker is cancelled. Buffered bytes are always flushed before returning,
/// including on errors, because they are valid data.
async fn fetch_segment(
    shared: Arc<Shared>,
    slot: SlotId,
    first_response: Option<Response>,
    cancel: CancellationToken,
) -> Result<(), TransferError> {
    let segment = shared.table().segment(slot);
    let response = match first_response {
        Some(response) => response,
        None => {
            let request = http::fetch_range(
                &shared.services.client,
                &shared.url,
                &shared.context,
                &shared.validators,
                segment.write_position(),
                segment.end,
            );
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(()),
                response = request => response?,
            }
        }
    };

    let _accepted = shared.accept_connection();
    // A split's range belongs to this connection only from now on; the
    // donor may have downloaded the start of it while the request was out.
    let skip = match shared.table().confirm_split(slot) {
        SplitConfirmation::Proceed { skip } => skip,
        SplitConfirmation::NothingLeft => return Ok(()),
    };
    let segment = shared.table().segment(slot);
    let mut pending = PendingWrite {
        offset: segment.write_position(),
        bytes: Vec::with_capacity(FLUSH_THRESHOLD_BYTES),
    };
    let received = receive_segment(&shared, slot, response, skip, &cancel, &mut pending).await;
    pending.flush(&shared, slot).await?;
    received
}

struct PendingWrite {
    offset: u64,
    bytes: Vec<u8>,
}

impl PendingWrite {
    async fn flush(&mut self, shared: &Arc<Shared>, slot: SlotId) -> Result<(), TransferError> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::replace(&mut self.bytes, Vec::with_capacity(FLUSH_THRESHOLD_BYTES));
        let length = bytes.len() as u64;
        write_at_blocking(Arc::clone(&shared.part), self.offset, bytes).await?;
        self.offset += length;
        shared.table().record_written(slot, length);
        Ok(())
    }
}

async fn receive_segment(
    shared: &Arc<Shared>,
    slot: SlotId,
    response: Response,
    mut skip: u64,
    cancel: &CancellationToken,
    pending: &mut PendingWrite,
) -> Result<(), TransferError> {
    let mut body = response.bytes_stream();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            next = body.next() => next,
        };
        let Some(chunk) = next else {
            return if shared.table().is_fully_claimed(slot) {
                Ok(())
            } else {
                Err(TransferError::TruncatedBody)
            };
        };
        let mut chunk = chunk?;
        if skip > 0 {
            let dropped = skip.min(chunk.len() as u64);
            skip -= dropped;
            chunk = chunk.slice(dropped as usize..);
            if chunk.is_empty() {
                continue;
            }
        }
        let accepted = shared
            .table()
            .claim(slot, chunk.len() as u64, Instant::now()) as usize;
        shared.services.throttle.acquire(accepted as u64).await;
        pending.bytes.extend_from_slice(&chunk[..accepted]);
        if pending.bytes.len() >= FLUSH_THRESHOLD_BYTES {
            pending.flush(shared, slot).await?;
        }
        if shared.table().is_fully_claimed(slot) {
            return Ok(());
        }
    }
}

struct StreamRun {
    part: File,
    part_file: PathBuf,
    target: PathBuf,
    first_response: Option<Response>,
    size: Option<u64>,
}

impl StreamRun {
    async fn drive(
        mut self,
        job: &TransferJob,
        services: &TransferServices,
        cancel: &CancellationToken,
        events: &Events,
    ) -> TransferOutcome {
        let part = Arc::new(self.part);
        let mut first_response = self.first_response.take();
        let mut attempt = 1;
        loop {
            let ended = match first_response.take() {
                Some(response) => {
                    stream_body(&part, response, self.size, services, cancel, events).await
                }
                None => match restart_stream(job, services, &part, cancel).await {
                    Ok(Some(response)) => {
                        stream_body(&part, response, self.size, services, cancel, events).await
                    }
                    Ok(None) => Ok(StreamEnd::Cancelled),
                    Err(error) => Err(error),
                },
            };
            match ended {
                Ok(StreamEnd::Complete) => break,
                Ok(StreamEnd::Cancelled) => return TransferOutcome::Stopped,
                Err(error) if error.is_transient() && attempt < MAX_STREAM_ATTEMPTS => {
                    tracing::warn!(download = %events.id, %error, attempt, "stream interrupted, restarting from zero");
                    attempt += 1;
                    tokio::select! {
                        _ = cancel.cancelled() => return TransferOutcome::Stopped,
                        _ = tokio::time::sleep(Duration::from_secs(1u64 << attempt)) => {}
                    }
                }
                Err(error) => {
                    return TransferOutcome::from_error(error, directory_of(&self.part_file))
                }
            }
        }
        if let Err(error) = part.sync_all() {
            return TransferOutcome::from_error(
                TransferError::Disk(error),
                directory_of(&self.part_file),
            );
        }
        drop(part);
        let destination_dir = directory_of(&self.target).to_path_buf();
        match finish_file_async(
            self.part_file,
            self.target,
            job.final_name.clone(),
            job.id,
            services.reserved.clone(),
            events,
        )
        .await
        {
            Ok(path) => TransferOutcome::Completed { path },
            Err(error) => TransferOutcome::from_error(error, &destination_dir),
        }
    }
}

/// Re-requests a non-resumable resource from the beginning.
async fn restart_stream(
    job: &TransferJob,
    services: &TransferServices,
    part: &File,
    cancel: &CancellationToken,
) -> Result<Option<Response>, TransferError> {
    part.set_len(0)?;
    let probe = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(None),
        probe = http::probe(&services.client, &job.url, &job.context) => probe?,
    };
    Ok(Some(probe.response))
}

enum StreamEnd {
    Complete,
    Cancelled,
}

async fn stream_body(
    part: &Arc<File>,
    response: Response,
    size: Option<u64>,
    services: &TransferServices,
    cancel: &CancellationToken,
    events: &Events,
) -> Result<StreamEnd, TransferError> {
    let mut body = response.bytes_stream();
    let mut offset = 0u64;
    let mut buffer = Vec::with_capacity(FLUSH_THRESHOLD_BYTES);
    let mut meter = SpeedMeter::default();
    let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
    let report = |received: u64, meter: &mut SpeedMeter| {
        meter.record(Instant::now(), received);
        events.send(TransferEvent::Progress {
            progress: TransferProgress::Streamed { size, received },
            bytes_per_second: meter.bytes_per_second(),
            connections: 1,
        });
    };

    let end = loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => break StreamEnd::Cancelled,
            _ = ticker.tick() => {
                report(offset + buffer.len() as u64, &mut meter);
                continue;
            }
            next = body.next() => next,
        };
        let Some(chunk) = next else {
            break StreamEnd::Complete;
        };
        let chunk = chunk?;
        services.throttle.acquire(chunk.len() as u64).await;
        buffer.extend_from_slice(&chunk);
        if buffer.len() >= FLUSH_THRESHOLD_BYTES {
            let length = buffer.len() as u64;
            let bytes = std::mem::replace(&mut buffer, Vec::with_capacity(FLUSH_THRESHOLD_BYTES));
            write_at_blocking(Arc::clone(part), offset, bytes).await?;
            offset += length;
        }
    };
    if !buffer.is_empty() {
        let length = buffer.len() as u64;
        write_at_blocking(Arc::clone(part), offset, buffer).await?;
        offset += length;
    }
    report(offset, &mut meter);
    if matches!(end, StreamEnd::Complete) && size.is_some_and(|size| size != offset) {
        return Err(TransferError::TruncatedBody);
    }
    Ok(end)
}
