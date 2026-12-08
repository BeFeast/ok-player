//! A local file's folder Up Next, listed off the caller's thread, for a shell that
//! keeps its own playlist.
//!
//! Opening a local file makes the rest of its folder the Up Next. Listing that
//! folder can take a long time on a sleeping network mount or in a folder with
//! thousands of entries, so a shell must not do it on its UI thread: it plays the
//! file at once with itself as the only item, starts a [`FolderScans`] job, and
//! folds the listing in when [`FolderScans::take_finished`] hands it back. A newer
//! open supersedes the job, and whatever the superseded job finds is dropped.
//!
//! The listing itself is the session's own (see `playlist::scan`): the same media
//! filter, the same natural order by file name, the same entry limit.
//!
//! An open of a selection that may hold folders (a file chooser's selection, a
//! drop) has the same problem one step earlier: the folders have to be listed
//! before anything can play. [`resolve_by_name`] settles a selection that needs
//! no filesystem access at once; any other goes to an [`OpenScans`] job, and the
//! shell plays what [`OpenScans::take_finished`] hands back.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use okp_core::playlist::PlaylistItem;

use crate::playlist::scan::{self, Classified, Finished, HostFilesystem, Inbox, Job, Outcome};

pub use crate::playlist::scan::{
    FOLDER_SCAN_LIMIT, Filesystem as FolderReader, Resolution as OpenResolution,
};

/// A finished listing of the folder of `file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderScanned {
    /// The file whose folder was listed.
    pub file: PathBuf,
    /// The folder's media in natural order by file name.
    pub siblings: Vec<PathBuf>,
}

impl FolderScanned {
    /// The Up Next once the folder is known: its media in natural order, with
    /// `file` first if the listing missed it, then every item of `current` the
    /// folder does not already hold (something queued while it was listed), in
    /// its order.
    pub fn merged_with(&self, current: &[PlaylistItem]) -> Vec<PlaylistItem> {
        let mut items = scan::folder_playlist(&self.file, self.siblings.clone());
        for item in current {
            if !items.contains(item) {
                items.push(item.clone());
            }
        }
        items
    }
}

struct ActiveScan {
    id: u64,
    cancel: Arc<AtomicBool>,
    /// The file the listing is for; a newer open in the same folder retargets it.
    file: PathBuf,
}

/// At most one folder listing in flight; starting a new one supersedes it.
pub struct FolderScans {
    reader: Arc<dyn FolderReader>,
    inbox: Inbox,
    next_job: u64,
    active: Option<ActiveScan>,
}

impl Default for FolderScans {
    fn default() -> Self {
        Self::with_reader(Arc::new(HostFilesystem))
    }
}

impl std::fmt::Debug for FolderScans {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FolderScans")
            .field("next_job", &self.next_job)
            .field("scanning", &self.is_scanning())
            .finish_non_exhaustive()
    }
}

impl FolderScans {
    /// Listings read through `reader`; tests pass a slow or huge one.
    pub fn with_reader(reader: Arc<dyn FolderReader>) -> Self {
        Self {
            reader,
            inbox: Arc::new(Mutex::new(Vec::new())),
            next_job: 0,
            active: None,
        }
    }

    /// List the folder of `file` on a thread of its own, superseding any listing
    /// in flight. Returns at once.
    ///
    /// A listing already in flight for the same folder is kept and retargeted at
    /// `file` instead: a thread stuck in a read of a hung mount cannot be stopped,
    /// so opening one file after another there must not pile up a stuck thread per
    /// open.
    pub fn start(&mut self, file: PathBuf) {
        if let Some(active) = self.active.as_mut()
            && active.file.parent().is_some()
            && active.file.parent() == file.parent()
        {
            active.file = file;
            return;
        }
        self.cancel();
        self.next_job = self.next_job.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let started = scan::spawn(
            Arc::clone(&self.reader),
            Job::Folder(file.clone()),
            self.next_job,
            Arc::clone(&cancel),
            Arc::clone(&self.inbox),
            Arc::new(|| {}),
        );
        if started {
            self.active = Some(ActiveScan {
                id: self.next_job,
                cancel,
                file,
            });
        }
    }

    /// Stop the listing in flight; whatever it reports is dropped.
    pub fn cancel(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    /// Whether a listing is in flight.
    pub fn is_scanning(&self) -> bool {
        self.active.is_some()
    }

    /// The listing in flight, once it has finished. A folder that could not be
    /// listed (unreadable, or more than [`FOLDER_SCAN_LIMIT`] entries) ends the
    /// job with nothing to merge; a superseded job's result never comes back.
    pub fn take_finished(&mut self) -> Option<FolderScanned> {
        let finished = std::mem::take(
            &mut *self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let mut scanned = None;
        for Finished { job, outcome } in finished {
            let Some(active) = self.active.take_if(|active| active.id == job) else {
                continue;
            };
            if let Outcome::Folder {
                siblings: Some(siblings),
                ..
            } = outcome
            {
                scanned = Some(FolderScanned {
                    file: active.file,
                    siblings,
                });
            }
        }
        scanned
    }
}

/// What an open of `sources` plays, when their names alone settle it: media
/// files and URLs play, subtitles are not media, and the only candidates being
/// playlist files or a source that may be a folder leaves it to an
/// [`OpenScans`] job (`None`). One local media file opens as a folder playlist,
/// several as a list in the given order without repeats.
pub fn resolve_by_name(sources: &[PlaylistItem]) -> Option<OpenResolution> {
    match scan::classify(sources) {
        Classified::Resolved(resolution) => Some(resolution),
        Classified::NeedsFilesystem => None,
    }
}

struct ActiveOpen {
    id: u64,
    cancel: Arc<AtomicBool>,
    /// The selection being resolved; the same selection again reuses the job.
    sources: Vec<PlaylistItem>,
}

/// At most one open resolution in flight; starting a new one supersedes it.
///
/// A resolution expands folders in natural order and in selection order, drops
/// repeats, and reads the first playlist file only when no media was found (the
/// session's `playlist::scan::resolve`).
pub struct OpenScans {
    reader: Arc<dyn FolderReader>,
    inbox: Inbox,
    next_job: u64,
    active: Option<ActiveOpen>,
}

impl Default for OpenScans {
    fn default() -> Self {
        Self::with_reader(Arc::new(HostFilesystem))
    }
}

impl std::fmt::Debug for OpenScans {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenScans")
            .field("next_job", &self.next_job)
            .field("scanning", &self.is_scanning())
            .finish_non_exhaustive()
    }
}

impl OpenScans {
    /// Resolutions read through `reader`; tests pass a slow or huge one.
    pub fn with_reader(reader: Arc<dyn FolderReader>) -> Self {
        Self {
            reader,
            inbox: Arc::new(Mutex::new(Vec::new())),
            next_job: 0,
            active: None,
        }
    }

    /// Resolve `sources` on a thread of its own, superseding any resolution in
    /// flight. Returns at once; false if no thread could be started.
    ///
    /// The same selection opened again while it is still being resolved keeps
    /// the job in flight: a thread stuck in a read of a hung mount cannot be
    /// stopped, so opening the same folder again must not pile up a stuck
    /// thread per open.
    pub fn start(&mut self, sources: Vec<PlaylistItem>) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.sources == sources)
        {
            return true;
        }
        self.cancel();
        self.next_job = self.next_job.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let started = scan::spawn(
            Arc::clone(&self.reader),
            Job::Resolve(sources.clone()),
            self.next_job,
            Arc::clone(&cancel),
            Arc::clone(&self.inbox),
            Arc::new(|| {}),
        );
        if started {
            self.active = Some(ActiveOpen {
                id: self.next_job,
                cancel,
                sources,
            });
        }
        started
    }

    /// Stop the resolution in flight; whatever it reports is dropped.
    pub fn cancel(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    /// Whether a resolution is in flight.
    pub fn is_scanning(&self) -> bool {
        self.active.is_some()
    }

    /// The resolution in flight, once it has finished; a superseded or
    /// cancelled job's result never comes back.
    pub fn take_finished(&mut self) -> Option<OpenResolution> {
        let finished = std::mem::take(
            &mut *self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let mut resolved = None;
        for Finished { job, outcome } in finished {
            if self.active.take_if(|active| active.id == job).is_none() {
                continue;
            }
            // A resolution job reports nothing else, but whatever ends the job in flight must end
            // the open too: a shell waiting on it would otherwise wait for good.
            resolved = Some(match outcome {
                Outcome::Resolved(resolution) => resolution,
                Outcome::Folder { .. } => OpenResolution::Nothing,
            });
        }
        resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::path::Path;
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    /// Folders with fixed entries; a listing of `held` waits until released.
    #[derive(Default)]
    struct HeldFolders {
        entries: Vec<(PathBuf, Vec<&'static str>)>,
        held: Option<PathBuf>,
        /// Hold `held` after its last entry instead of before the first: the listing has read
        /// everything and no longer looks at its cancel flag.
        hold_at_end: bool,
        reads: std::sync::atomic::AtomicUsize,
        released: Mutex<bool>,
        wake: Condvar,
    }

    impl HeldFolders {
        fn wait_for_release(&self) {
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self.wake.wait(released).unwrap();
            }
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.wake.notify_all();
        }
    }

    impl FolderReader for HeldFolders {
        fn read_dir(&self, dir: &Path) -> io::Result<Box<dyn Iterator<Item = PathBuf> + '_>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let held = self.held.as_deref() == Some(dir);
            if held && !self.hold_at_end {
                self.wait_for_release();
            }
            let names = self
                .entries
                .iter()
                .find(|(path, _)| path == dir)
                .map(|(_, names)| names.clone())
                .ok_or(io::ErrorKind::NotFound)?;
            let dir = dir.to_path_buf();
            let end = std::iter::from_fn(move || {
                if held && self.hold_at_end {
                    self.wait_for_release();
                }
                None
            });
            Ok(Box::new(
                names.into_iter().map(move |name| dir.join(name)).chain(end),
            ))
        }

        fn is_dir(&self, path: &Path) -> bool {
            self.entries.iter().any(|(dir, _)| dir == path)
        }

        fn read_to_string(&self, _: &Path) -> io::Result<String> {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    fn finished_within(scans: &mut FolderScans, limit: Duration) -> Option<FolderScanned> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(scanned) = scans.take_finished() {
                return Some(scanned);
            }
            if !scans.is_scanning() || Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn start_returns_while_the_listing_is_held_and_the_result_arrives_after() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(
                PathBuf::from("/media"),
                vec![
                    "Episode 10.mkv",
                    "Episode 2.mkv",
                    "notes.txt",
                    "Episode 1.mkv",
                ],
            )],
            held: Some(PathBuf::from("/media")),
            ..HeldFolders::default()
        });
        let mut scans = FolderScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        let started = Instant::now();
        scans.start(PathBuf::from("/media/Episode 2.mkv"));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "start must not wait for the listing"
        );
        assert!(scans.is_scanning());
        assert_eq!(scans.take_finished(), None, "the listing is still held");

        folders.release();
        let scanned = finished_within(&mut scans, Duration::from_secs(5)).expect("listing");
        assert_eq!(
            scanned.merged_with(&[local("/media/Episode 2.mkv")]),
            [
                local("/media/Episode 1.mkv"),
                local("/media/Episode 2.mkv"),
                local("/media/Episode 10.mkv"),
            ]
        );
        assert!(!scans.is_scanning());
    }

    #[test]
    fn a_superseded_listing_is_dropped() {
        let folders = Arc::new(HeldFolders {
            entries: vec![
                (PathBuf::from("/a"), vec!["0.mkv", "1.mkv"]),
                (PathBuf::from("/b"), vec!["y.mkv", "x.mkv"]),
            ],
            held: Some(PathBuf::from("/a")),
            ..HeldFolders::default()
        });
        let mut scans = FolderScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        scans.start(PathBuf::from("/a/1.mkv"));
        scans.start(PathBuf::from("/b/y.mkv"));
        let newer = finished_within(&mut scans, Duration::from_secs(5)).expect("newer listing");
        assert_eq!(newer.file, PathBuf::from("/b/y.mkv"));

        // The older listing finishes after all; it never comes back.
        folders.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(scans.take_finished(), None);
    }

    #[test]
    fn a_listing_that_read_everything_before_it_was_superseded_is_dropped() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/a"), vec!["0.mkv", "1.mkv"])],
            held: Some(PathBuf::from("/a")),
            hold_at_end: true,
            ..HeldFolders::default()
        });
        let mut scans = FolderScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        scans.start(PathBuf::from("/a/1.mkv"));
        std::thread::sleep(Duration::from_millis(50));
        // The newer open's folder cannot be listed, so nothing it reports can mask the older one.
        scans.start(PathBuf::from("/gone/y.mkv"));
        std::thread::sleep(Duration::from_millis(50));
        // The older listing is past its last cancel check: it reports, and must be ignored.
        folders.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(scans.take_finished(), None);
        assert!(!scans.is_scanning());
    }

    #[test]
    fn another_open_in_a_folder_being_listed_reuses_the_listing() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/nas"), vec!["b.mkv", "a.mkv", "c.mkv"])],
            held: Some(PathBuf::from("/nas")),
            ..HeldFolders::default()
        });
        let mut scans = FolderScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        // The mount hangs; the user opens one file after another from it.
        for name in ["a.mkv", "b.mkv", "c.mkv"] {
            scans.start(PathBuf::from("/nas").join(name));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            folders.reads.load(Ordering::SeqCst),
            1,
            "one stuck listing per folder, not one per open"
        );

        folders.release();
        let scanned = finished_within(&mut scans, Duration::from_secs(5)).expect("listing");
        assert_eq!(scanned.file, PathBuf::from("/nas/c.mkv"), "the latest open");
        assert_eq!(
            scanned.merged_with(&[local("/nas/c.mkv")]),
            [
                local("/nas/a.mkv"),
                local("/nas/b.mkv"),
                local("/nas/c.mkv")
            ]
        );
    }

    #[test]
    fn a_cancelled_listing_is_dropped() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/a"), vec!["0.mkv"])],
            held: Some(PathBuf::from("/a")),
            ..HeldFolders::default()
        });
        let mut scans = FolderScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);
        scans.start(PathBuf::from("/a/0.mkv"));
        scans.cancel();
        folders.release();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!scans.is_scanning());
        assert_eq!(scans.take_finished(), None);
    }

    #[test]
    fn an_unreadable_folder_ends_the_listing_with_nothing_to_merge() {
        let mut scans = FolderScans::with_reader(Arc::new(HeldFolders::default()));
        scans.start(PathBuf::from("/missing/a.mkv"));
        assert_eq!(finished_within(&mut scans, Duration::from_secs(5)), None);
        assert!(!scans.is_scanning());
    }

    #[test]
    fn items_queued_while_listing_follow_the_folder() {
        let scanned = FolderScanned {
            file: PathBuf::from("/m/c.mkv"),
            siblings: vec![PathBuf::from("/m/a.mkv"), PathBuf::from("/m/b.mkv")],
        };
        let queued = PlaylistItem::Url("https://example.test/next.mp4".to_owned());
        assert_eq!(
            scanned.merged_with(&[local("/m/c.mkv"), queued.clone(), local("/m/a.mkv")]),
            [
                local("/m/c.mkv"),
                local("/m/a.mkv"),
                local("/m/b.mkv"),
                queued
            ]
        );
    }

    fn resolved_within(scans: &mut OpenScans, limit: Duration) -> Option<OpenResolution> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(resolved) = scans.take_finished() {
                return Some(resolved);
            }
            if !scans.is_scanning() || Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_selection_of_media_files_resolves_by_name_and_a_folder_does_not() {
        assert_eq!(
            resolve_by_name(&[local("/m/a.mkv")]),
            Some(OpenResolution::Folder(PathBuf::from("/m/a.mkv")))
        );
        assert_eq!(
            resolve_by_name(&[
                local("/m/b.mkv"),
                local("/m/a.srt"),
                local("/m/b.mkv"),
                local("/m/a.mkv")
            ]),
            Some(OpenResolution::List(vec![
                local("/m/b.mkv"),
                local("/m/a.mkv")
            ]))
        );
        assert_eq!(
            resolve_by_name(&[local("/m/a.srt")]),
            Some(OpenResolution::Nothing)
        );
        assert_eq!(
            resolve_by_name(&[local("/m/a.mkv"), local("/m/Season 1")]),
            None
        );
        assert_eq!(resolve_by_name(&[local("/m/list.m3u")]), None);
    }

    #[test]
    fn an_open_returns_while_its_folders_are_held_and_resolves_in_selection_order_after() {
        let folders = Arc::new(HeldFolders {
            entries: vec![
                (
                    PathBuf::from("/tv/S2"),
                    vec!["E10.mkv", "E2.mkv", "cover.jpg"],
                ),
                (PathBuf::from("/tv/S1"), vec!["E1.mkv", ".E0.mkv"]),
            ],
            held: Some(PathBuf::from("/tv/S2")),
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        let started = Instant::now();
        assert!(scans.start(vec![
            local("/tv/S2"),
            local("/tv/S1"),
            local("/tv/S2/E2.mkv")
        ]));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "start must not wait for the folders"
        );
        assert!(scans.is_scanning());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(scans.take_finished(), None, "the folder is still held");

        folders.release();
        assert_eq!(
            resolved_within(&mut scans, Duration::from_secs(5)),
            Some(OpenResolution::List(vec![
                local("/tv/S2/E2.mkv"),
                local("/tv/S2/E10.mkv"),
                local("/tv/S1/E1.mkv"),
            ]))
        );
        assert!(!scans.is_scanning());
    }

    #[test]
    fn a_superseded_open_resolution_is_dropped() {
        let folders = Arc::new(HeldFolders {
            entries: vec![
                (PathBuf::from("/slow"), vec!["a.mkv"]),
                (PathBuf::from("/fast"), vec!["x.mkv"]),
            ],
            held: Some(PathBuf::from("/slow")),
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        assert!(scans.start(vec![local("/slow")]));
        assert!(scans.start(vec![local("/fast")]));
        assert_eq!(
            resolved_within(&mut scans, Duration::from_secs(5)),
            Some(OpenResolution::Folder(PathBuf::from("/fast/x.mkv")))
        );

        folders.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(scans.take_finished(), None);
    }

    #[test]
    fn the_same_selection_opened_again_while_held_reuses_the_resolution() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/nas"), vec!["b.mkv", "a.mkv"])],
            held: Some(PathBuf::from("/nas")),
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);

        // The first read is stuck in the mount before the folder is opened again.
        assert!(scans.start(vec![local("/nas")]));
        let deadline = Instant::now() + Duration::from_secs(5);
        while folders.reads.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..2 {
            assert!(scans.start(vec![local("/nas")]));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            folders.reads.load(Ordering::SeqCst),
            1,
            "one stuck listing per selection, not one per open"
        );

        folders.release();
        assert_eq!(
            resolved_within(&mut scans, Duration::from_secs(5)),
            Some(OpenResolution::List(vec![
                local("/nas/a.mkv"),
                local("/nas/b.mkv")
            ]))
        );
    }

    #[test]
    fn a_cancelled_open_resolution_is_dropped() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/a"), vec!["0.mkv", "1.mkv"])],
            held: Some(PathBuf::from("/a")),
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);
        assert!(scans.start(vec![local("/a")]));
        scans.cancel();
        folders.release();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!scans.is_scanning());
        assert_eq!(scans.take_finished(), None);
    }

    #[test]
    fn a_selection_without_media_resolves_to_nothing() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/docs"), vec!["a.txt", "b.pdf"])],
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);
        assert!(scans.start(vec![local("/docs"), local("/missing")]));
        assert_eq!(
            resolved_within(&mut scans, Duration::from_secs(5)),
            Some(OpenResolution::Nothing)
        );
    }

    #[test]
    fn any_report_for_the_open_in_flight_ends_it() {
        let folders = Arc::new(HeldFolders {
            entries: vec![(PathBuf::from("/a"), vec!["0.mkv"])],
            held: Some(PathBuf::from("/a")),
            ..HeldFolders::default()
        });
        let mut scans = OpenScans::with_reader(Arc::clone(&folders) as Arc<dyn FolderReader>);
        assert!(scans.start(vec![local("/a")]));
        let job = scans.active.as_ref().expect("a job in flight").id;
        // Not something a resolution reports; it must still settle the open, not leave it pending.
        scans.inbox.lock().unwrap().push(Finished {
            job,
            outcome: Outcome::Folder {
                file: PathBuf::from("/a/0.mkv"),
                siblings: None,
            },
        });
        assert_eq!(scans.take_finished(), Some(OpenResolution::Nothing));
        assert!(!scans.is_scanning());
        scans.cancel();
        folders.release();
    }
}
