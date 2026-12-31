# Changelog

All notable changes to Downpour are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [1.3.2] - 2026-12-31

### Added

- The Download button on videos and its quality menu show about how large each
  quality of a stream is, such as `720p · ~450 MB`, when the stream tells its
  bitrate.
- The "download again" warning shows the earlier file's size and why the link
  matched it, and can be turned off for a site. Downloads that are not finished
  always warn.
- Settings shows the version of Downpour.

### Changed

- Settings is split into pages (General, Appearance, Folders, Downloads, Video,
  and Browser) instead of one long list.
- The light and dark switch moved to the top of the sidebar, and the Settings
  gear no longer looks like it.
- Minimizing goes to the taskbar for everyone who had the older default, hiding
  to the tray, saved. If you chose the tray yourself, choose it again under
  **Settings > General**.

### Fixed

- Opening Downpour from another virtual desktop shows its window there, not on
  the desktop where it was minimized or closed to the tray.

## [1.3.1] - 2026-12-31

### Added

- The quality menu of the Download button on videos shows the size of every
  file it lists, not only the best one's.

### Fixed

- A second, different video stream from the same page is no longer reported as
  already downloaded, or dropped when both are sent at once.

## [1.3.0] - 2026-12-31

### Added

- The Download button on videos shows the size of the file it downloads, when
  the server tells it. Streams show only their quality.
- The button's quality menu also lists the files of players that offer one
  file per quality, so the best one can be downloaded while another plays.

### Fixed

- A link that serves different files depending on the page it was opened from
  is no longer reported as already downloaded.
- A partly loaded video no longer reports the size of the loaded piece as the
  size of the file.

## [1.2.0] - 2026-12-11

### Added

- In-progress downloads (`.dppart` and stream track files) are kept in a
  temporary folder until complete, then moved to the destination folder
  (including across different drives without overwriting existing files).
- A **Temporary folder** setting under **Settings -> Saving** (defaults to the
  app data folder's `temp` subfolder).
- Split archive volumes (such as `.part1.rar`, `.7z.001`, `.z01`) are
  classified and captured like their archive format.

### Fixed

- Rejects HTML/text error pages returned in place of binary archives or media
  files instead of saving them as completed downloads.
- Deleting stale temporary files on download restart so orphaned track or part
  files are not left behind.
- Reports the actual temporary or destination folder when a stream download
  runs out of disk space.
- Case-only rename rollback on Windows no longer fails with `AlreadyExists`.

## [1.1.0] - 2026-11-27

### Added

- Pick several downloads at once: click, Shift+click for a run, Ctrl+click to
  add or drop one, and Ctrl+Shift+click to add a run.
- Usual Windows list keys: Ctrl+A, Shift+Up/Down, Shift+Home/End, Home/End,
  and Ctrl+C to copy the picked addresses.
- Drag one or more downloads onto a queue in the sidebar to move them there,
  or drop between rows in a queue view to reorder them.
- The right-click menu and Remove work on a whole group of picked downloads.
- Captured videos are named after the page title, while the tab still shows
  the site that started them.
- A "Capture videos from this computer" switch in the Firefox add-on, off by
  default, so videos from `localhost` and `127.0.0.1` are left alone.
- A one-time notification the first time closing the window sends it to the
  system tray.

### Changed

- Minimizing keeps the window on the taskbar, like other Windows apps. Closing
  still hides it to the tray. Both can be changed in Settings.
- Renaming a download edits only the name. The extension shows beside it and
  stays the same.
- A name typed in the download dialog keeps the file's extension. A typed
  extension replaces one that was only guessed from the address.
- The on-video Download button stays inside the visible window.
- The installer uses the Downpour colors.

### Fixed

- Unfinished files are never overwritten by a stream rename.
- A failed save at startup is retried.
- A late background save could overwrite the download list after the app
  restarted in the same process.

### Upgrade note

- Download lists saved by 1.1.0 cannot be read by 1.0.0. Lists from 1.0.0 load
  in 1.1.0 as before.

## [1.0.0] - 2026-10-29

The first public release: a fast download manager for Windows 10 and 11, with
a Firefox add-on.

### Added

- Several connections per file, with pause, resume and crash recovery.
- Video streams (HLS and DASH) joined into one MP4, with a quality choice.
- A Download button on videos in Firefox, and a list of the media on each page.
- Takes over Firefox downloads with their cookies, in private windows and
  containers too.
- Queues, categories, speed limits, statistics and a link checker.
- Windows notifications, taskbar progress, tray icon, Start with Windows, and
  keeping the PC awake while downloading.
- A command line tool, `downpour-cli`.
- 10 color themes, with the Downpour theme as the default.

[1.3.2]: https://github.com/algometrix/downpour/compare/v1.3.1...v1.3.2
[1.3.1]: https://github.com/algometrix/downpour/compare/v1.3.0...v1.3.1
[1.3.0]: https://github.com/algometrix/downpour/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/algometrix/downpour/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/algometrix/downpour/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/algometrix/downpour/releases/tag/v1.0.0
