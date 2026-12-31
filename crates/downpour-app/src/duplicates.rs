//! Whether a link from the browser is a download the user already has.
//!
//! The same address is usually the same file. Some sites, though, serve every
//! file from one address and decide by the page the visitor came from, so an
//! address met on another page counts only when the sizes agree as well. When
//! either page is unknown, the address alone decides. A video stream's address
//! often carries a token in its query that changes with every visit, so a
//! stream found on the same page counts as the same when its path is the same.
//! The page alone is not enough: one page can play many videos.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use downpour_core::category::CategoryId;
use downpour_core::{DownloadId, DownloadStatus, DownloadView};
use url::Url;

use crate::browser_link::BrowserLink;
use crate::site::Site;

/// A browser link, told apart by whether the user already has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    New(BrowserLink),
    /// Waits for the user to say whether to download it again.
    Known(BrowserLink, Duplicate),
}

/// An earlier download of the same link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Duplicate {
    pub id: DownloadId,
    pub url: Url,
    pub file_name: String,
    pub category: CategoryId,
    pub size: Option<u64>,
    pub standing: Standing,
    pub likeness: Likeness,
}

/// Why a link is taken for an earlier download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Likeness {
    SameAddress,
    /// The same stream on the same page, with another token in its query.
    SameStream,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Finished, and the file is still where it was saved.
    Downloaded {
        file: PathBuf,
        finished_at_unix: Option<u64>,
    },
    Unfinished(Unfinished),
}

/// Where a download that is not finished stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfinished {
    Waiting,
    Running,
    Paused,
    Failed,
    WaitingForSpace,
}

impl Unfinished {
    /// `None` for a finished download.
    fn of(status: &DownloadStatus) -> Option<Unfinished> {
        Some(match status {
            DownloadStatus::Queued => Unfinished::Waiting,
            DownloadStatus::Connecting | DownloadStatus::Downloading => Unfinished::Running,
            DownloadStatus::Paused => Unfinished::Paused,
            DownloadStatus::Failed { .. } => Unfinished::Failed,
            DownloadStatus::WaitingForSpace { .. } => Unfinished::WaitingForSpace,
            DownloadStatus::Completed => return None,
        })
    }
}

impl Duplicate {
    /// Whether turning the warning off for a site covers this one. An
    /// unfinished copy always warns: a second one would run next to it.
    pub fn can_be_silenced(&self) -> bool {
        match self.standing {
            Standing::Downloaded { .. } => true,
            Standing::Unfinished(_) => false,
        }
    }

    /// Lower is the better match to show: one that is not finished, since
    /// it is the one to act on, then the most recently finished.
    fn preference(&self) -> (bool, Reverse<Option<u64>>) {
        match &self.standing {
            Standing::Unfinished(_) => (false, Reverse(None)),
            Standing::Downloaded {
                finished_at_unix, ..
            } => (true, Reverse(*finished_at_unix)),
        }
    }
}

/// The links of one hand-off, told apart; a link that repeats an earlier
/// one of the same hand-off is not kept, only counted.
#[derive(Debug)]
pub struct Classified {
    pub arrivals: Vec<Arrival>,
    pub repeats: usize,
}

/// What tells whether two links are one download (see the module's rules).
#[derive(Debug)]
struct Identity {
    address: Url,
    page: Option<Url>,
    size: Option<u64>,
    is_stream: bool,
}

impl Identity {
    fn of_link(link: &BrowserLink) -> Identity {
        Identity {
            address: without_fragment(link.url()),
            page: link.page().map(without_fragment),
            size: link.size(),
            is_stream: link.stream().is_some(),
        }
    }

    fn of_download(download: &DownloadView) -> Identity {
        Identity {
            address: without_fragment(&download.url),
            page: download.page().as_ref().map(without_fragment),
            size: download.size,
            is_stream: download.stream.is_some(),
        }
    }

    /// `None` when the two are different downloads.
    fn likeness(&self, other: &Identity) -> Option<Likeness> {
        if self.address == other.address
            && (!self.is_on_another_page(other) || self.same_size(other))
        {
            return Some(Likeness::SameAddress);
        }
        self.is_same_stream_with_new_token(other)
            .then_some(Likeness::SameStream)
    }

    /// The host is not compared: a site may serve each visit from another one.
    fn is_same_stream_with_new_token(&self, other: &Identity) -> bool {
        let same_page = self.page.is_some() && self.page == other.page;
        self.is_stream
            && other.is_stream
            && same_page
            && self.address.path() == other.address.path()
    }

    /// An unknown page is no evidence of another one.
    fn is_on_another_page(&self, other: &Identity) -> bool {
        matches!((&self.page, &other.page), (Some(page), Some(other_page)) if page != other_page)
    }

    fn same_size(&self, other: &Identity) -> bool {
        self.size.is_some() && self.size == other.size
    }
}

/// Tells each link apart against the current downloads. A link from a site
/// in `quiet_sites` counts as new where its warning can be silenced.
pub fn classify(
    links: Vec<BrowserLink>,
    downloads: &[DownloadView],
    quiet_sites: &BTreeSet<Site>,
    file_exists: impl Fn(&Path) -> bool,
) -> Classified {
    let mut kept: Vec<Identity> = Vec::new();
    let mut classified = Classified {
        arrivals: Vec::new(),
        repeats: 0,
    };
    for link in links {
        let identity = Identity::of_link(&link);
        if kept
            .iter()
            .any(|earlier| identity.likeness(earlier).is_some())
        {
            classified.repeats += 1;
            continue;
        }
        let is_quiet = link.site().is_some_and(|site| quiet_sites.contains(&site));
        let duplicate = find_duplicate(&identity, downloads, &file_exists)
            .filter(|duplicate| !(is_quiet && duplicate.can_be_silenced()));
        classified.arrivals.push(match duplicate {
            Some(duplicate) => Arrival::Known(link, duplicate),
            None => Arrival::New(link),
        });
        kept.push(identity);
    }
    classified
}

/// The earlier download with this identity, if any. A finished download whose file
/// is gone does not count: downloading it again is the obvious thing to do.
fn find_duplicate(
    identity: &Identity,
    downloads: &[DownloadView],
    file_exists: impl Fn(&Path) -> bool,
) -> Option<Duplicate> {
    downloads
        .iter()
        .filter_map(|download| {
            let likeness = identity.likeness(&Identity::of_download(download))?;
            let standing = match (Unfinished::of(&download.status), &download.target) {
                (Some(unfinished), _) => Standing::Unfinished(unfinished),
                (None, Some(file)) if file_exists(file) => Standing::Downloaded {
                    file: file.clone(),
                    finished_at_unix: download.finished_at_unix,
                },
                (None, _) => return None,
            };
            Some(Duplicate {
                id: download.id,
                url: download.url.clone(),
                file_name: download.file_name.clone(),
                category: download.category,
                size: download.size,
                standing,
                likeness,
            })
        })
        .min_by_key(Duplicate::preference)
}

/// The address without its `#fragment`, which only scrolls the page and
/// is not a different file or page.
fn without_fragment(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    url
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_link::tests::{item, link};
    use downpour_core::limiter::DownloadLimit;
    use downpour_core::stream::{StreamFormat, VideoQuality};
    use downpour_core::{QueueId, StreamView};
    use downpour_protocol::messages::BrowserDownload;

    fn view(id: u64, url: &str, status: DownloadStatus) -> DownloadView {
        DownloadView {
            id: DownloadId(id),
            file_name: format!("file-{id}.bin"),
            rename: downpour_core::RenameParts {
                stem: format!("file-{id}"),
                extension: downpour_core::RenameExtension::Kept(Some("bin".to_owned())),
            },
            url: Url::parse(url).unwrap(),
            page_url: None,
            referrer: None,
            queue: QueueId::MAIN,
            directory: PathBuf::from("D:/dl"),
            target: Some(PathBuf::from(format!("D:/dl/file-{id}.bin"))),
            category: CategoryId(0),
            status,
            size: None,
            received: 0,
            bytes_per_second: 0,
            connections: 0,
            segments: Vec::new(),
            resumable: None,
            size_is_estimate: false,
            progress_fraction: None,
            stream: None,
            added_at_unix: 0,
            finished_at_unix: None,
            stopping: false,
            speed_limit: DownloadLimit::FollowSettings,
            can_start_now: false,
        }
    }

    fn finished(id: u64, url: &str, at: Option<u64>) -> DownloadView {
        DownloadView {
            finished_at_unix: at,
            ..view(id, url, DownloadStatus::Completed)
        }
    }

    fn stream_on_page(id: u64, url: &str, page: &str) -> DownloadView {
        DownloadView {
            page_url: Some(Url::parse(page).unwrap()),
            stream: Some(StreamView {
                format: StreamFormat::Hls,
                quality: VideoQuality::Best,
                variant: None,
                merging: false,
            }),
            ..finished(id, url, Some(10))
        }
    }

    fn link_on_page(url: &str, page: &str) -> BrowserLink {
        BrowserLink::parse(BrowserDownload {
            page_url: Some(page.into()),
            ..item(url)
        })
        .unwrap()
    }

    fn duplicate_of(
        link: &BrowserLink,
        downloads: &[DownloadView],
        file_exists: impl Fn(&Path) -> bool,
    ) -> Option<Duplicate> {
        find_duplicate(&Identity::of_link(link), downloads, file_exists)
    }

    const EVERY_FILE_EXISTS: fn(&Path) -> bool = |_| true;
    static NO_QUIET_SITES: BTreeSet<Site> = BTreeSet::new();

    #[test]
    fn the_same_address_is_a_duplicate_whatever_its_fragment() {
        let downloads = [finished(1, "https://cdn.example/a.zip", Some(5))];
        let found = duplicate_of(
            &link("https://cdn.example/a.zip#top"),
            &downloads,
            EVERY_FILE_EXISTS,
        )
        .unwrap();
        assert_eq!(found.id, DownloadId(1));
        assert_eq!(found.likeness, Likeness::SameAddress);
        assert!(matches!(found.standing, Standing::Downloaded { .. }));
        assert_eq!(
            duplicate_of(
                &link("https://cdn.example/b.zip"),
                &downloads,
                EVERY_FILE_EXISTS
            ),
            None
        );
    }

    #[test]
    fn one_address_on_two_pages_is_two_files_unless_the_sizes_agree() {
        let address = "https://site.example/download";
        let first_page = "https://site.example/files/first";
        let second_page = "https://site.example/files/second";
        let on_first_page = |size| DownloadView {
            page_url: Some(Url::parse(first_page).unwrap()),
            size,
            ..finished(1, address, Some(5))
        };
        let link_from = |page: &str, size| {
            BrowserLink::parse(BrowserDownload {
                page_url: Some(page.into()),
                size,
                ..item(address)
            })
            .unwrap()
        };
        let is_duplicate = |link: BrowserLink, download: DownloadView| {
            duplicate_of(&link, &[download], EVERY_FILE_EXISTS).is_some()
        };

        assert!(!is_duplicate(
            link_from(second_page, None),
            on_first_page(None)
        ));
        assert!(!is_duplicate(
            link_from(second_page, Some(700)),
            on_first_page(Some(900))
        ));
        assert!(is_duplicate(
            link_from(second_page, Some(900)),
            on_first_page(Some(900))
        ));
        assert!(is_duplicate(
            link_from(&format!("{first_page}#comments"), None),
            on_first_page(None)
        ));
        // Older records know their page only as the referrer.
        let referred_from_first_page = DownloadView {
            page_url: None,
            referrer: Some(first_page.to_owned()),
            ..on_first_page(None)
        };
        assert!(!is_duplicate(
            link_from(second_page, None),
            referred_from_first_page
        ));
        // Without a page there is nothing to tell the two apart by.
        assert!(is_duplicate(link(address), on_first_page(None)));
    }

    #[test]
    fn a_quiet_site_warns_only_about_unfinished_downloads() {
        let address = "https://cdn.example/a.zip";
        let page = "https://www.site.example/watch";
        let quiet = BTreeSet::from([Site::of_host("site.example").unwrap()]);
        let is_new = |download: DownloadView, page: &str| {
            let arrivals = classify(
                vec![link_on_page(address, page)],
                &[download],
                &quiet,
                EVERY_FILE_EXISTS,
            )
            .arrivals;
            matches!(arrivals.as_slice(), [Arrival::New(_)])
        };
        assert!(is_new(finished(1, address, Some(5)), page));
        assert!(!is_new(view(1, address, DownloadStatus::Paused), page));
        let elsewhere = "https://other.example/watch";
        assert!(!is_new(finished(1, address, Some(5)), elsewhere));
    }

    #[test]
    fn a_finished_download_whose_file_is_gone_is_not_a_duplicate() {
        let downloads = [finished(1, "https://cdn.example/a.zip", Some(5))];
        assert_eq!(
            duplicate_of(&link("https://cdn.example/a.zip"), &downloads, |_| false),
            None
        );
    }

    #[test]
    fn an_unfinished_copy_wins_then_the_newest_then_one_of_unknown_age() {
        let address = "https://cdn.example/a.zip";
        let downloads = [
            finished(1, address, None),
            finished(2, address, Some(5)),
            finished(3, address, Some(9)),
            view(4, address, DownloadStatus::Paused),
        ];
        let best = |downloads: &[DownloadView]| {
            duplicate_of(&link(address), downloads, EVERY_FILE_EXISTS)
                .unwrap()
                .id
        };
        assert_eq!(best(&downloads), DownloadId(4));
        assert_eq!(best(&downloads[..3]), DownloadId(3));
        assert_eq!(best(&downloads[..2]), DownloadId(2));
        let paused = duplicate_of(&link(address), &downloads, EVERY_FILE_EXISTS).unwrap();
        assert_eq!(paused.standing, Standing::Unfinished(Unfinished::Paused));
    }

    #[test]
    fn a_stream_from_the_same_page_is_a_duplicate_despite_a_new_token() {
        let page = "https://site.example/watch/3";
        let downloads = [stream_on_page(
            1,
            "https://cdn.example/v/master.m3u8?token=old",
            page,
        )];
        let stream = link_on_page("https://cdn.example/v/master.m3u8?token=new", page);
        let found = duplicate_of(&stream, &downloads, EVERY_FILE_EXISTS).unwrap();
        assert_eq!(found.id, DownloadId(1));
        assert_eq!(found.likeness, Likeness::SameStream);
        // A file from the same page is not the same file.
        let file = link_on_page("https://cdn.example/other.zip", page);
        assert_eq!(duplicate_of(&file, &downloads, EVERY_FILE_EXISTS), None);
    }

    #[test]
    fn two_videos_on_one_page_are_not_duplicates() {
        let page = "https://site.example/watch";
        let first = "https://cdn.example/v/first.m3u8";
        let second = "https://cdn.example/v/second.m3u8";
        let downloads = [stream_on_page(1, first, page)];
        assert_eq!(
            duplicate_of(&link_on_page(second, page), &downloads, EVERY_FILE_EXISTS),
            None
        );
        let classified = classify(
            vec![link_on_page(first, page), link_on_page(second, page)],
            &[],
            &NO_QUIET_SITES,
            EVERY_FILE_EXISTS,
        );
        assert_eq!(classified.repeats, 0);
        assert_eq!(classified.arrivals.len(), 2);
    }

    #[test]
    fn a_mixed_batch_is_told_apart_link_by_link() {
        let downloads = [view(7, "https://cdn.example/a.zip", DownloadStatus::Queued)];
        let arrivals = classify(
            vec![
                link("https://cdn.example/new.zip"),
                link("https://cdn.example/a.zip"),
            ],
            &downloads,
            &NO_QUIET_SITES,
            EVERY_FILE_EXISTS,
        )
        .arrivals;
        assert!(matches!(&arrivals[0], Arrival::New(link) if link.url().path() == "/new.zip"));
        assert!(matches!(
            &arrivals[1],
            Arrival::Known(
                _,
                Duplicate {
                    id: DownloadId(7),
                    standing: Standing::Unfinished(Unfinished::Waiting),
                    ..
                }
            )
        ));
        assert!(
            classify(Vec::new(), &downloads, &NO_QUIET_SITES, EVERY_FILE_EXISTS)
                .arrivals
                .is_empty()
        );
    }

    #[test]
    fn the_same_link_twice_in_one_hand_off_counts_once() {
        let classified = classify(
            vec![
                link("https://cdn.example/a.zip"),
                link("https://cdn.example/a.zip#again"),
                link("https://cdn.example/b.zip"),
            ],
            &[],
            &NO_QUIET_SITES,
            EVERY_FILE_EXISTS,
        );
        assert_eq!(classified.repeats, 1);
        assert_eq!(classified.arrivals.len(), 2);
        assert!(classified
            .arrivals
            .iter()
            .all(|arrival| matches!(arrival, Arrival::New(_))));
    }

    #[test]
    fn one_address_from_two_pages_in_one_hand_off_is_kept_twice() {
        let address = "https://site.example/download";
        let classified = classify(
            vec![
                link_on_page(address, "https://site.example/files/first"),
                link_on_page(address, "https://site.example/files/second"),
            ],
            &[],
            &NO_QUIET_SITES,
            EVERY_FILE_EXISTS,
        );
        assert_eq!(classified.repeats, 0);
        assert_eq!(classified.arrivals.len(), 2);
    }

    #[test]
    fn two_streams_from_one_page_in_one_hand_off_count_once() {
        let page = "https://site.example/watch/3";
        let classified = classify(
            vec![
                link_on_page("https://cdn.example/v/master.m3u8?token=a", page),
                link_on_page("https://cdn.example/v/master.m3u8?token=b", page),
            ],
            &[],
            &NO_QUIET_SITES,
            EVERY_FILE_EXISTS,
        );
        assert_eq!(classified.repeats, 1);
        assert_eq!(classified.arrivals.len(), 1);
    }
}
