//! The watch history for a shell that drives its own engine (the GTK shell, #993):
//! the session's history store, written on the history writer thread, with the
//! session's history events.
//!
//! A shell over [`crate::Session`] gets all of this through the session. A shell
//! that still owns its player records through [`ShellHistory::store_mut`] as
//! before, hands the result to the writer with [`ShellHistory::save`] instead of
//! writing the file on its own thread, and reads what happened with
//! [`ShellHistory::poll`]. Removing, clearing, Trash, retention and bookmarks
//! wait for their own write, as on macOS, so a shell reports them only once they
//! are on disk.

use std::io;
use std::path::PathBuf;

use okp_core::history::HistoryWriteResult;
use okp_core::playlist::PlaylistItem;

use super::{HistoryEvent, HistoryRetention, HistoryStore, SessionHistory, Writer};
use crate::coalesce::Coalescer;
use crate::protocol::Event;

/// The history of one shell process; see the module documentation.
pub struct ShellHistory {
    history: SessionHistory,
    queue: Coalescer,
}

impl std::fmt::Debug for ShellHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHistory")
            .field("store", &self.history.store)
            .finish_non_exhaustive()
    }
}

impl ShellHistory {
    /// The history document at `path`, pruned to `retention` on startup.
    #[must_use]
    pub fn open_path(path: PathBuf, retention: HistoryRetention) -> Self {
        Self::with_store(HistoryStore::open_path(path), retention)
    }

    /// A history that is never written, for tests.
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with_store(HistoryStore::in_memory(), HistoryRetention::default())
    }

    fn with_store(store: HistoryStore, retention: HistoryRetention) -> Self {
        Self {
            history: SessionHistory::with_store_and_retention(store, retention),
            queue: Coalescer::new(),
        }
    }

    /// The store, for reads.
    #[must_use]
    pub fn store(&self) -> &HistoryStore {
        &self.history.store
    }

    /// The store, to record progress, opens and per-file choices. What changed is
    /// written by the next [`ShellHistory::save`].
    pub fn store_mut(&mut self) -> &mut HistoryStore {
        &mut self.history.store
    }

    /// Hand what changed to the writer thread. Returns at once; a failed write
    /// comes back from [`ShellHistory::poll`] as `save_failed`.
    pub fn save(&mut self) {
        self.history.collect(&mut self.queue);
        self.history.flush(&mut self.queue);
    }

    /// What happened since the last call: `changed` after every handed-over
    /// change, `save_failed` once while writes keep failing. A change left
    /// unsaved by a failed write is saved again once
    /// [`super::PROGRESS_SAVE_INTERVAL`] has passed, as the session does.
    pub fn poll(&mut self) -> Vec<HistoryEvent> {
        self.history.collect(&mut self.queue);
        if self
            .history
            .next_save()
            .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.history.flush(&mut self.queue);
        }
        self.queue
            .drain()
            .into_iter()
            .filter_map(|event| match event {
                Event::History { event } => Some(event),
                _ => None,
            })
            .collect()
    }

    /// Save, wait until the file is written and report what happened, as the
    /// session does when it closes.
    pub fn finish(&mut self) -> Vec<HistoryEvent> {
        self.save();
        if let Some(writer) = &self.history.writer {
            writer.wait_idle();
        }
        self.poll()
    }

    /// Forget `source` and wait for the write. `active` says it is playing:
    /// its later incidental saves are suppressed until it is opened again.
    pub fn remove_source(&mut self, source: &PlaylistItem, active: bool) -> io::Result<bool> {
        let result =
            self.write_through(|store, write| store.remove_source_with(source, active, write));
        if matches!(result, Ok(true)) {
            self.changed();
        }
        result
    }

    /// The history half of a confirmed move to Trash, by the session's
    /// `commit_trashed` rule: `Ok(true)` when the entry was still listed. A
    /// playing source stays out of the history even when the write fails.
    pub fn commit_trashed(
        &mut self,
        source: &PlaylistItem,
        unload_current: bool,
    ) -> io::Result<bool> {
        self.history
            .commit_trashed_entry(source, unload_current, &mut self.queue)
    }

    /// Clear every entry, keeping `active_source` out until it is opened again,
    /// and wait for the write. Returns how many entries went.
    pub fn clear(&mut self, active_source: Option<&PlaylistItem>) -> io::Result<usize> {
        let result =
            self.write_through(|store, write| store.clear_counted_with(active_source, write));
        if matches!(result, Ok(removed) if removed > 0) {
            self.changed();
        }
        result
    }

    /// Prune entries older than `days` and wait for the write.
    pub fn prune_older_than(&mut self, days: i64) -> io::Result<usize> {
        let result = self.write_through(|store, write| store.prune_older_than_with(days, write));
        if matches!(result, Ok(removed) if removed > 0) {
            self.changed();
        }
        result
    }

    /// Add a bookmark and wait for the write.
    pub fn add_bookmark(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
    ) -> io::Result<HistoryWriteResult> {
        let result = self.write_through(|store, write| {
            store.add_bookmark_with(source, time, title, private_session, write)
        });
        if matches!(result, Ok(HistoryWriteResult::Changed)) {
            self.changed();
        }
        result
    }

    /// Remove the bookmark nearest `time` and wait for the write.
    pub fn remove_bookmark(&mut self, source: &PlaylistItem, time: f64) -> io::Result<bool> {
        let result =
            self.write_through(|store, write| store.remove_bookmark_with(source, time, write));
        if matches!(result, Ok(true)) {
            self.changed();
        }
        result
    }

    /// Read the file again after it could not be read (Try again).
    pub fn retry_read(&mut self) {
        self.history.retry_read(&mut self.queue);
    }

    /// Run one waited-for write: anything the writer finished before is
    /// collected first, so the result is this write's.
    fn write_through<T>(
        &mut self,
        change: impl FnOnce(&mut HistoryStore, &dyn Fn(Vec<u8>) -> io::Result<()>) -> io::Result<T>,
    ) -> io::Result<T> {
        self.history.collect(&mut self.queue);
        let writer: Option<&Writer> = self.history.writer.as_ref();
        let write = |document: Vec<u8>| writer.map_or(Ok(()), |writer| writer.write_now(document));
        let result = change(&mut self.history.store, &write);
        match &result {
            Ok(_) => {
                self.history.save_failing = false;
                self.history.unsaved_since = None;
            }
            Err(_) => {
                // Written again with the next timed save, as the session does.
                self.history.store.mark_unsaved();
                self.history
                    .unsaved_since
                    .get_or_insert_with(std::time::Instant::now);
            }
        }
        result
    }

    fn changed(&mut self) {
        self.queue.push_once(Event::History {
            event: HistoryEvent::Changed {},
        });
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use okp_core::nfo_metadata::HistoryTitleUpdate;
    use okp_test_fixtures::unique_temp_dir;

    use super::*;

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn record(history: &mut ShellHistory, source: &PlaylistItem, position: f64) {
        history.store_mut().record_source_with_title(
            source,
            position,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
    }

    #[test]
    fn a_save_is_written_by_the_writer_thread_and_reported_as_changed() {
        let root = unique_temp_dir("okp-shell-history-save");
        let path = root.path().join("history.json");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        history.save();
        assert_eq!(history.finish(), vec![HistoryEvent::Changed {}]);
        assert_eq!(
            HistoryStore::open_path(path).resume_position_for_source(&movie),
            Some(120.0)
        );
        assert!(history.poll().is_empty(), "nothing new after the write");
    }

    #[test]
    fn a_failing_save_is_reported_once_and_the_change_is_kept() {
        let mut history = ShellHistory::open_path(
            PathBuf::from("/dev/null/history.json"),
            HistoryRetention::Forever,
        );
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        history.save();
        let events = history.finish();
        assert!(
            matches!(
                events.as_slice(),
                [HistoryEvent::Changed {}, HistoryEvent::SaveFailed { .. }]
            ),
            "{events:?}"
        );
        record(&mut history, &movie, 130.0);
        history.save();
        assert_eq!(history.finish(), vec![HistoryEvent::Changed {}]);
        assert_eq!(
            history.store().resume_position_for_source(&movie),
            Some(130.0)
        );
    }

    #[test]
    fn waited_writes_are_on_disk_when_they_return() {
        let root = unique_temp_dir("okp-shell-history-waited");
        let path = root.path().join("history.json");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        let other = local("/media/other.mkv");
        record(&mut history, &movie, 120.0);
        record(&mut history, &other, 60.0);
        assert_eq!(
            history.add_bookmark(&movie, 30.0, None, false).unwrap(),
            HistoryWriteResult::Changed
        );
        assert_eq!(
            HistoryStore::open_path(path.clone()).bookmarks(&movie),
            vec![30.0]
        );
        assert!(history.remove_bookmark(&movie, 30.0).unwrap());
        assert!(
            HistoryStore::open_path(path.clone())
                .bookmarks(&movie)
                .is_empty()
        );
        assert!(history.remove_source(&other, false).unwrap());
        assert_eq!(HistoryStore::open_path(path.clone()).entry_count(), 1);
        assert_eq!(history.clear(Some(&movie)).unwrap(), 1);
        assert_eq!(HistoryStore::open_path(path).entry_count(), 0);
        // The playing file stays out after Clear until it is opened again.
        record(&mut history, &movie, 140.0);
        assert_eq!(history.store().entry_count(), 0);
        assert!(history.poll().contains(&HistoryEvent::Changed {}));
    }

    #[test]
    fn trash_says_whether_the_entry_was_listed_and_keeps_a_playing_source_out() {
        let root = unique_temp_dir("okp-shell-history-trash");
        let mut history =
            ShellHistory::open_path(root.path().join("history.json"), HistoryRetention::Forever);
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        assert!(history.commit_trashed(&movie, false).unwrap());
        assert!(!history.commit_trashed(&movie, false).unwrap());

        let mut failing = ShellHistory::open_path(
            PathBuf::from("/dev/null/history.json"),
            HistoryRetention::Forever,
        );
        record(&mut failing, &movie, 120.0);
        assert!(failing.commit_trashed(&movie, true).is_err());
        assert_eq!(
            failing.store().entry_count(),
            1,
            "the failed removal rolls back"
        );
        assert!(failing.store().is_source_suppressed(&movie));
    }

    #[test]
    fn a_failed_waited_write_is_saved_again_by_the_timed_save() {
        let mut history = ShellHistory::open_path(
            PathBuf::from("/dev/null/history.json"),
            HistoryRetention::Forever,
        );
        let movie = local("/media/movie.mkv");
        record(&mut history, &movie, 120.0);
        assert!(history.history.next_save().is_none());
        assert!(history.remove_source(&movie, false).is_err());
        assert!(
            history.history.next_save().is_some(),
            "a failed write schedules the next timed save"
        );
    }

    #[test]
    fn try_again_reads_the_file_once_it_can_be_read_and_writes_go_on() {
        let root = unique_temp_dir("okp-shell-history-retry");
        let path = root.path().join("history.json");
        fs::write(&path, b"not json").expect("corrupt fixture");
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        assert!(history.store().read_failed());

        let mut repaired = HistoryStore::open_path(root.path().join("repaired.json"));
        repaired.record_source_with_title(
            &local("/media/movie.mkv"),
            120.0,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        repaired.save().expect("repaired document");
        fs::copy(root.path().join("repaired.json"), &path).expect("repair the file");

        history.retry_read();
        assert!(!history.store().read_failed());
        assert_eq!(history.store().entry_count(), 1);
        let other = local("/media/other.mkv");
        record(&mut history, &other, 60.0);
        history.save();
        let _ = history.finish();
        let reloaded = HistoryStore::open_path(path);
        assert_eq!(reloaded.entry_count(), 2);
        assert_eq!(reloaded.resume_position_for_source(&other), Some(60.0));
    }

    /// #1059: a path that is not UTF-8 keeps its exact bytes through the writer thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_utf8_path_keeps_its_bytes_through_the_writer() {
        use std::os::unix::ffi::OsStrExt;

        let root = unique_temp_dir("okp-shell-history-non-utf8");
        let path = root.path().join("history.json");
        let first = PlaylistItem::Local(
            root.path()
                .join(std::ffi::OsStr::from_bytes(b"song\xe9.mkv")),
        );
        let second = PlaylistItem::Local(
            root.path()
                .join(std::ffi::OsStr::from_bytes(b"song\xe8.mkv")),
        );
        let mut history = ShellHistory::open_path(path.clone(), HistoryRetention::Forever);
        record(&mut history, &first, 120.0);
        record(&mut history, &second, 240.0);
        history.save();
        let _ = history.finish();
        let reloaded = HistoryStore::open_path(path);
        assert_eq!(reloaded.resume_position_for_source(&first), Some(120.0));
        assert_eq!(reloaded.resume_position_for_source(&second), Some(240.0));
    }
}
