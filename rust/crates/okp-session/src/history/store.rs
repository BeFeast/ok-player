//! The watch-history file: the okp-core history document in one JSON file under
//! the shell's data directory.
//!
//! Lifted from the GTK shell's `HistoryStore` together with its tests. The file
//! keeps the Linux schema (`okp_core::history::History`, pretty-printed), so a
//! history written by either build loads in the other. Writes go to a temporary
//! file that is flushed and then renamed over the real one, so an interrupted
//! write leaves the previous file intact. A file that was there but could not be
//! read is moved aside before the first write, never overwritten.
//!
//! Bookmarks, clearing and retention pruning stay in the GTK store until their
//! macOS issues lift them.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use okp_core::history::{
    History, HistoryMarks, HistoryOpenIntent, HistoryOpenUpdate, HistoryProgressUpdate,
    HistoryRecordingSession, HistoryWriteMode, HistoryWriteResult, Preferences,
};
use okp_core::nfo_metadata::HistoryTitleUpdate;
use okp_core::playlist::PlaylistItem;
use okp_core::recents_shelf::{HistoryItem, WelcomeShelf};

use super::disk::DiskQuestions;
use super::writer::Waker;

/// File name of the history document inside the data directory, as on Linux.
pub const HISTORY_FILE_NAME: &str = "history.json";

/// The history document, the set of entries worth listing, and the per-session
/// write guards. Every mutation marks the store dirty; [`HistoryStore::save`]
/// writes it.
#[derive(Debug)]
pub struct HistoryStore {
    /// Where the document lives; `None` keeps it in memory only.
    file: Option<HistoryFile>,
    data: History,
    /// What Home and the search list: not the files that were gone when the history was opened.
    listable_paths: BTreeSet<String>,
    /// Asks whether the files are there, until all are answered. A file is listed until then.
    files: Option<DiskQuestions<String, bool>>,
    recording_session: HistoryRecordingSession,
    dirty: bool,
    read_failed: bool,
    cleared: bool,
    /// Unix seconds now; a parameter so tests can pin the clock.
    clock: fn() -> i64,
}

impl HistoryStore {
    /// Open the history in `data_dir`. A missing file is an empty history; an
    /// unreadable or unrecognised one is an empty history with
    /// [`HistoryStore::read_failed`] set, and the first save moves it aside to
    /// `history.json.unreadable-<unix seconds>` before writing.
    pub fn open(data_dir: &Path) -> Self {
        Self::open_path(data_dir.join(HISTORY_FILE_NAME))
    }

    /// Open the history document at `path`.
    pub fn open_path(path: PathBuf) -> Self {
        Self::open_path_with_clock(path, unix_now)
    }

    pub(crate) fn open_path_with_clock(path: PathBuf, clock: fn() -> i64) -> Self {
        let (mut data, read_failed) = match fs::read_to_string(&path) {
            Ok(json) => match History::load(&json) {
                Some(data) => (data, false),
                None => (History::default(), true),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (History::default(), false),
            Err(_) => (History::default(), true),
        };
        let renamed = drop_parent_steps(&mut data);
        let mut store = Self::with_data(Some(path), data, clock);
        store.dirty = renamed;
        store.read_failed = read_failed;
        if let Some(file) = store.file.as_mut() {
            file.unread = read_failed;
        }
        store
    }

    /// A history that is never written anywhere.
    pub fn in_memory() -> Self {
        Self::with_data(None, History::default(), unix_now)
    }

    fn with_data(path: Option<PathBuf>, data: History, clock: fn() -> i64) -> Self {
        // A share whose server is gone answers with an error: its films stay listed.
        let files = DiskQuestions::new(|key: &String| media_is_there(key) != Some(false));
        Self::asking(path, data, clock, files, FILES_WAIT)
    }

    /// `files` is asked about every local file. What has not answered after `wait` answers to
    /// [`Self::take_file_answers`].
    fn asking(
        path: Option<PathBuf>,
        data: History,
        clock: fn() -> i64,
        files: DiskQuestions<String, bool>,
        wait: Duration,
    ) -> Self {
        files.ask(
            data.files
                .keys()
                .filter_map(|key| match PlaylistItem::from_history_key(key) {
                    PlaylistItem::Local(file) => Some((key.clone(), Some(file), key.clone())),
                    PlaylistItem::Url(_) => None,
                }),
        );
        files.settle(wait);
        let mut store = Self {
            file: path.map(|path| HistoryFile {
                path,
                unread: false,
                kept: None,
            }),
            listable_paths: data.files.keys().cloned().collect(),
            files: Some(files),
            data,
            recording_session: HistoryRecordingSession::default(),
            dirty: false,
            read_failed: false,
            cleared: false,
            clock,
        };
        store.take_file_answers();
        store
    }

    /// Have `waker` called when a file answers that was silent when the history was opened.
    pub(super) fn set_files_waker(&self, waker: Waker) {
        if let Some(files) = &self.files {
            files.set_waker(waker);
        }
    }

    /// Take in what the disk said about the files since. True when one is not listed any more.
    pub(super) fn take_file_answers(&mut self) -> bool {
        let Some(files) = &self.files else {
            return false;
        };
        let settled = files.settle(Duration::ZERO);
        let mut changed = false;
        for (key, there) in files.take() {
            changed |= !there && self.listable_paths.remove(&key);
        }
        if settled {
            self.files = None;
        }
        changed
    }

    /// `key` was opened now, so it is there: an older answer does not count any more.
    fn list(&mut self, key: String) {
        if let Some(files) = &self.files {
            files.retain(|asked| asked != key);
        }
        self.listable_paths.insert(key);
    }

    /// The file could not be read or parsed when the store was opened. It stays
    /// set after saves: what the file held is not in this history.
    pub fn read_failed(&self) -> bool {
        self.read_failed
    }

    /// The user cleared watch history in this session and nothing new has been
    /// recorded yet.
    pub fn was_cleared(&self) -> bool {
        self.cleared
    }

    /// How many entries are stored in the history document.
    pub fn entry_count(&self) -> usize {
        self.data.files.len()
    }

    /// Where the file that could not be read was moved before the first save,
    /// once that has happened.
    pub fn unreadable_copy(&self) -> Option<&Path> {
        self.file.as_ref().and_then(HistoryFile::kept)
    }

    /// Changes not yet written.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Unix seconds now, by the store's clock.
    pub fn now_unix(&self) -> i64 {
        (self.clock)()
    }

    pub(super) fn document(&self) -> &History {
        &self.data
    }

    /// Display-time repair must never initiate a write. The next real
    /// history edit can persist this metadata along with the user's changes.
    pub(super) fn recover_youtube_titles(
        &mut self,
        saved: &std::collections::BTreeMap<String, String>,
    ) -> bool {
        self.data.recover_youtube_titles(saved)
    }

    pub(super) fn is_listed(&self, path: &str) -> bool {
        self.listable_paths.contains(path)
    }

    pub(super) fn edit_document(
        &mut self,
        edit: impl FnOnce(&mut History) -> bool,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<bool> {
        let before = self.snapshot();
        if !edit(&mut self.data) {
            return Ok(false);
        }
        self.dirty = true;
        self.commit_with(before, write)?;
        Ok(true)
    }

    /// Whether the row of `source` is hidden from History, when it has a row.
    #[cfg(test)]
    pub(super) fn hidden_from_history(&self, source: &PlaylistItem) -> Option<bool> {
        self.data
            .files
            .get(&source.history_key())
            .map(|entry| entry.view.hidden_from_history)
    }

    /// Only a confirmed, recorded reopen cancels a dismissal. Periodic saves
    /// from the existing play must leave the user's choice intact.
    pub(super) fn confirmed_open(&mut self, source: &PlaylistItem, private: bool) {
        if self.write_mode(source, private) != HistoryWriteMode::Record {
            return;
        }
        let key = source.history_key();
        if let Some(entry) = self.data.files.get_mut(&key)
            && (entry.view.hidden_from_history || entry.view.hidden_from_continue)
        {
            entry.view.hidden_from_history = false;
            entry.view.hidden_from_continue = false;
            self.dirty = true;
        }
    }

    fn mark_device(&mut self, path: &str) {
        if let Some(record) = self.data.files.get_mut(path) {
            record.view.device = Some(
                match std::env::consts::OS {
                    "macos" => "Mac",
                    "linux" => "Linux",
                    "windows" => "Windows",
                    other => other,
                }
                .to_owned(),
            );
        }
    }

    /// Record a progress sample for `source`.
    pub fn record_source_with_title(
        &mut self,
        source: &PlaylistItem,
        position: f64,
        duration: f64,
        finished: bool,
        private_session: bool,
        title_update: HistoryTitleUpdate,
    ) {
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self.data.record_progress(
            &key,
            HistoryProgressUpdate {
                position,
                duration,
                finished,
                updated_at_unix: self.now_unix(),
                title: title_update,
            },
            mode,
        );
        if result == HistoryWriteResult::Changed {
            // Device attribution belongs to a confirmed open. A progress
            // sample alone must preserve an older entry's optional metadata.
            self.list(key);
            self.cleared = false;
            self.dirty = true;
        }
    }

    /// Keep the earlier point separately. Never create a row here: a user may
    /// have removed the entry or cleared the entire history during playback.
    pub(super) fn record_preview(
        &mut self,
        source: &PlaylistItem,
        position: f64,
        private_session: bool,
    ) {
        if self.write_mode(source, private_session) != HistoryWriteMode::Record {
            return;
        }
        let now = self.now_unix();
        if let Some(record) = self.data.files.get_mut(&source.history_key()) {
            record.preview_from = Some(position);
            record.updated_at_unix = now;
            self.mark_device(&source.history_key());
            self.dirty = true;
        }
    }

    /// Record the engine's successful-open lifecycle edge. Unlike progress samples,
    /// this remains valid for live sources whose duration is unknown.
    pub fn record_source_opened(
        &mut self,
        source: &PlaylistItem,
        duration: Option<f64>,
        private_session: bool,
        title_update: HistoryTitleUpdate,
    ) {
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self.data.record_opened(
            &key,
            HistoryOpenUpdate {
                duration,
                updated_at_unix: self.now_unix(),
                title: title_update,
            },
            mode,
        );
        if result == HistoryWriteResult::Changed {
            if okp_core::youtube_open::is_youtube_url(&key) {
                self.data.recover_youtube_titles(&Default::default());
            }
            self.mark_device(&key);
            self.list(key);
            self.cleared = false;
            self.dirty = true;
        }
    }

    pub(super) fn enrich_url_title(
        &mut self,
        source: &PlaylistItem,
        title: &str,
        private_session: bool,
    ) -> bool {
        if self.write_mode(source, private_session) != HistoryWriteMode::Record {
            return false;
        }
        let Some(record) = self.data.files.get_mut(&source.history_key()) else {
            return false;
        };
        if record.view.hidden_from_history || record.title.as_deref() == Some(title) {
            return false;
        }
        record.title = Some(title.to_owned());
        self.dirty = true;
        true
    }

    /// Release a per-source removal guard only for a user-initiated reopen.
    pub fn begin_source_open(&mut self, source: &PlaylistItem, intent: HistoryOpenIntent) {
        self.recording_session.source_opened(source, intent);
    }

    /// Keep lifecycle writes for `source` out of History for the rest of this
    /// playback session. Used after a successful Trash even when the following
    /// History save fails.
    pub fn suppress_source(&mut self, source: &PlaylistItem) {
        self.recording_session.suppress(source);
    }

    /// Keep `source` out of History as something of a private session: until the viewer opens
    /// it, or an ordinary queue comes to it.
    pub fn suppress_private(&mut self, source: &PlaylistItem) {
        self.recording_session.suppress_private(source);
    }

    /// See [`HistoryRecordingSession::played_after_removal`].
    pub(crate) fn played_after_removal(&mut self, source: &PlaylistItem) {
        self.recording_session.played_after_removal(source);
    }

    /// See [`HistoryRecordingSession::queue_reached`].
    pub(crate) fn queue_reached(&mut self, source: &PlaylistItem) {
        self.recording_session.queue_reached(source);
    }

    /// See [`HistoryRecordingSession::release_private`].
    pub(crate) fn release_private(&mut self, source: &PlaylistItem) {
        self.recording_session.release_private(source);
    }

    /// Why `source` is kept out of History.
    pub fn marks(&self, source: &PlaylistItem) -> HistoryMarks {
        self.recording_session.marks(source)
    }

    /// See [`HistoryRecordingSession::restore_marks`].
    pub fn restore_marks(&mut self, source: &PlaylistItem, marks: HistoryMarks) {
        self.recording_session.restore_marks(source, marks);
    }

    /// Whether lifecycle writes for `source` are suppressed for the rest of this
    /// playback session (after removing or trashing the media that plays, or a private session).
    pub fn is_source_suppressed(&self, source: &PlaylistItem) -> bool {
        self.recording_session.is_suppressed(source)
    }

    /// Whether playing `source` in a public session leaves an entry: not one the user just
    /// removed, nor a locator that only this process can play. Only such a source may leave
    /// a poster, as it goes with the entry.
    pub fn records(&self, source: &PlaylistItem) -> bool {
        self.recording_session.write_mode(source, false) == HistoryWriteMode::Record
    }

    /// Mark `source` watched to the end, clearing its resume position so the next
    /// open starts at zero. Returns the entry's stored duration when a record was
    /// actually changed.
    pub fn mark_source_finished(
        &mut self,
        source: &PlaylistItem,
        private_session: bool,
    ) -> Option<f64> {
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self.data.mark_finished(&key, self.now_unix(), mode);
        if result != HistoryWriteResult::Changed {
            return None;
        }
        self.dirty = true;
        self.mark_device(&key);
        self.data.files.get(&key).map(|record| record.duration)
    }

    /// Where reopening `source` should start, by the core resume rule.
    pub fn resume_position_for_source(&self, source: &PlaylistItem) -> Option<f64> {
        self.data.resume_position(&source.history_key())
    }

    /// How long `source` is, when History knows it.
    pub fn duration_of(&self, source: &PlaylistItem) -> Option<f64> {
        let record = self.data.files.get(&source.history_key())?;
        Some(record.duration).filter(|all| all.is_finite() && *all > 0.0)
    }

    /// Whether History has an entry for `source`, whatever is in it.
    pub(crate) fn knows(&self, source: &PlaylistItem) -> bool {
        self.data.files.contains_key(&source.history_key())
    }

    /// Where an open of `source` starts and which remembered choices it gets,
    /// by the rules both shells follow: a private session restores nothing, and
    /// resuming also needs the resume setting on. The position follows the core
    /// resume rule (past the opening part, before the end, unfinished).
    pub fn restore_for_open(
        &self,
        source: &PlaylistItem,
        private_session: bool,
        resume_enabled: bool,
    ) -> OpenRestore {
        if private_session {
            return OpenRestore::default();
        }
        OpenRestore {
            resume_from: resume_enabled
                .then(|| self.resume_position_for_source(source))
                .flatten(),
            choices: self.playback_preferences_for_source(source),
        }
    }

    /// Record a progress save for `source`. With a finite position and a
    /// positive duration it records where the media is (the position held
    /// within the duration). Without one, a URL is still recorded as opened, as
    /// a live stream may never report a duration; a local file records nothing.
    pub fn record_sample(
        &mut self,
        source: &PlaylistItem,
        sample: Option<(f64, f64)>,
        private_session: bool,
        title_update: HistoryTitleUpdate,
    ) {
        match sample.filter(|(position, duration)| {
            position.is_finite() && duration.is_finite() && *duration > 0.0
        }) {
            Some((position, duration)) => self.record_source_with_title(
                source,
                position.clamp(0.0, duration),
                duration,
                false,
                private_session,
                title_update,
            ),
            None if matches!(source, PlaylistItem::Url(_)) => {
                self.record_source_opened(source, None, private_session, title_update)
            }
            None => {}
        }
    }

    /// Sorted `(time, custom_title)` bookmark entries persisted for `source`.
    pub fn named_bookmarks(&self, source: &PlaylistItem) -> Vec<(f64, Option<String>)> {
        self.data.named_bookmarks(&source.history_key())
    }

    /// Sorted bookmark times persisted for `source` (empty when none).
    pub fn bookmarks(&self, source: &PlaylistItem) -> Vec<f64> {
        self.data
            .files
            .get(&source.history_key())
            .map(|record| record.bookmarks.clone())
            .unwrap_or_default()
    }

    /// Add a persistent bookmark for `source` and write the file in the same
    /// step, rolling back on IO failure so memory and disk stay in lock-step: a
    /// caller that reports "bookmarked" only after `Changed` never advertises a
    /// mark a crash would lose. `Unchanged` means a mark already sat there,
    /// `Suppressed` that the private session (or a removal guard) gated it.
    pub fn add_bookmark_persisted(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
    ) -> io::Result<HistoryWriteResult> {
        let (result, before) = self.add_bookmark_unsaved(source, time, title, private_session);
        if let Some(before) = before {
            self.commit(before)?;
        }
        Ok(result)
    }

    /// Add a persistent bookmark for `source` and write through `write`, rolling back on
    /// IO failure so memory and disk stay in lock-step.
    pub(crate) fn add_bookmark_with(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<HistoryWriteResult> {
        let (result, before) = self.add_bookmark_unsaved(source, time, title, private_session);
        if let Some(before) = before {
            self.commit_with(before, write)?;
        }
        Ok(result)
    }

    fn add_bookmark_unsaved(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: Option<&str>,
        private_session: bool,
    ) -> (HistoryWriteResult, Option<HistoryStoreSnapshot>) {
        let before = self.snapshot();
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self
            .data
            .add_named_bookmark(&key, time, title, self.now_unix(), mode);
        if result != HistoryWriteResult::Changed {
            return (result, None);
        }
        self.list(key);
        self.cleared = false;
        self.dirty = true;
        (result, Some(before))
    }

    /// Rename a persistent bookmark for `source` and write through `write`, rolling back on
    /// IO failure.
    pub(crate) fn rename_bookmark_with(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        title: &str,
        private_session: bool,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<HistoryWriteResult> {
        let before = self.snapshot();
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self
            .data
            .rename_bookmark(&key, time, title, self.now_unix(), mode);
        if result != HistoryWriteResult::Changed {
            return Ok(result);
        }
        self.dirty = true;
        self.commit_with(before, write)?;
        Ok(result)
    }

    /// Remove the bookmark nearest `time` for `source` and write the file,
    /// restoring the prior store if the write fails, so a mark removed only in
    /// memory never reappears on the next launch. `Ok(false)` means nothing
    /// matched and nothing was written. Explicit deletions remain available in a
    /// private session.
    pub fn remove_bookmark_persisted(
        &mut self,
        source: &PlaylistItem,
        time: f64,
    ) -> io::Result<bool> {
        let Some(before) = self.remove_bookmark_unsaved(source, time) else {
            return Ok(false);
        };
        self.commit(before)?;
        Ok(true)
    }

    /// Remove a persistent bookmark for `source` and write through `write`, rolling back on
    /// IO failure. Explicit deletions remain available in a private session.
    pub(crate) fn remove_bookmark_with(
        &mut self,
        source: &PlaylistItem,
        time: f64,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(before) = self.remove_bookmark_unsaved(source, time) else {
            return Ok(false);
        };
        self.commit_with(before, write)?;
        Ok(true)
    }

    fn remove_bookmark_unsaved(
        &mut self,
        source: &PlaylistItem,
        time: f64,
    ) -> Option<HistoryStoreSnapshot> {
        let before = self.snapshot();
        if !self.data.remove_bookmark(&source.history_key(), time) {
            return None;
        }
        self.dirty = true;
        Some(before)
    }

    /// Merge per-file playback preferences for `source`.
    pub fn record_source_preferences(
        &mut self,
        source: &PlaylistItem,
        preferences: Preferences,
        private_session: bool,
    ) {
        let key = source.history_key();
        let mode = self.write_mode(source, private_session);
        let result = self
            .data
            .record_preferences(&key, preferences, self.now_unix(), mode);
        if result == HistoryWriteResult::Changed {
            self.list(key);
            self.cleared = false;
            self.dirty = true;
        }
    }

    /// The preferences remembered for `source`, if any.
    pub fn playback_preferences_for_source(&self, source: &PlaylistItem) -> Option<Preferences> {
        self.data
            .files
            .get(&source.history_key())
            .map(|record| record.preferences.clone())
            .filter(|preferences| !preferences.is_empty())
    }

    /// Ranked model for the idle Continue Watching shelf. Private sessions gate
    /// writes only; existing records remain readable.
    pub fn welcome_shelf(&self, limit: usize) -> WelcomeShelf {
        okp_core::recents_shelf::select_where(&self.data, limit, |path| {
            self.listable_paths.contains(path)
        })
    }

    /// Newest-first rows for the explicit History surface, filtered in shared core.
    pub fn search(&self, query: &str) -> Vec<HistoryItem> {
        okp_core::recents_shelf::search_where(&self.data, query, |path| {
            self.listable_paths.contains(path)
        })
    }

    pub fn search_including_missing(&self, query: &str) -> Vec<HistoryItem> {
        okp_core::recents_shelf::search(&self.data, query)
    }

    /// The History page: every entry matching `query`, newest first, with media
    /// that is gone still listed and marked unavailable, so it can be removed.
    /// At most `limit` rows when given; the flag says whether more match. `available`
    /// tells whether the media of a key can be opened, and must not wait for a disk.
    pub(super) fn page_rows(
        &self,
        query: &str,
        limit: Option<usize>,
        available: impl Fn(&str) -> bool,
    ) -> (Vec<HistoryPageRow>, bool) {
        let mut items = self.search_including_missing(query);
        let has_more = limit.is_some_and(|limit| items.len() > limit);
        if let Some(limit) = limit {
            items.truncate(limit);
        }
        let row = |item: HistoryItem| HistoryPageRow {
            available: available(&item.path),
            item,
        };
        let rows = items.into_iter().map(row).collect();
        (rows, has_more)
    }

    /// Remove one exact local-or-URL identity and persist it atomically. If `active` is true,
    /// every later incidental write for that source is suppressed until an explicit reopen.
    /// A failed save restores both the record and the session guard.
    pub fn remove_source_persisted(
        &mut self,
        source: &PlaylistItem,
        active: bool,
    ) -> io::Result<bool> {
        let Some(before) = self.remove_unsaved(source, active) else {
            return Ok(false);
        };
        self.commit(before)?;
        Ok(true)
    }

    /// [`HistoryStore::remove_source_persisted`] that hands the resulting
    /// document to `write` instead of writing the file itself.
    pub(crate) fn remove_source_with(
        &mut self,
        source: &PlaylistItem,
        active: bool,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(before) = self.remove_unsaved(source, active) else {
            return Ok(false);
        };
        self.commit_with(before, write)?;
        Ok(true)
    }

    /// The listed local files, whose presence only the disk can tell.
    pub(crate) fn local_keys(&self) -> Vec<String> {
        self.data
            .files
            .iter()
            .filter(|(key, record)| {
                !record.view.hidden_from_history
                    && matches!(PlaylistItem::from_history_key(key), PlaylistItem::Local(_))
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// The address of every online entry.
    pub(crate) fn urls(&self) -> impl Iterator<Item = String> + '_ {
        self.data
            .files
            .keys()
            .filter_map(|key| match PlaylistItem::from_history_key(key) {
                PlaylistItem::Url(url) => Some(url),
                PlaylistItem::Local(_) => None,
            })
    }

    /// Remove the entries of `keys` in one write and return how many went. Nothing is
    /// removed if the write fails.
    pub(crate) fn remove_keys_with(
        &mut self,
        keys: &[String],
        active: Option<&PlaylistItem>,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<usize> {
        let before = self.snapshot();
        let removed = keys.iter().filter(|key| self.data.remove(key)).count();
        if removed == 0 {
            return Ok(0);
        }
        for key in keys {
            self.listable_paths.remove(key);
        }
        if let Some(active) = active.filter(|active| keys.contains(&active.history_key())) {
            self.recording_session.suppress(active);
        }
        self.dirty = true;
        self.commit_with(before, write)?;
        Ok(removed)
    }

    /// Move the entry of `from` to `to`, where its media is now.
    pub(crate) fn relocate_with(
        &mut self,
        from: &PlaylistItem,
        to: &PlaylistItem,
        active: bool,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<bool> {
        let before = self.snapshot();
        let (old, new) = (from.history_key(), to.history_key());
        if !self.data.relocate(&old, &new) {
            return Ok(false);
        }
        self.listable_paths.remove(&old);
        self.list(new);
        if active {
            self.recording_session.suppress(from);
        }
        self.dirty = true;
        self.commit_with(before, write)?;
        Ok(true)
    }

    /// Remove `source` in memory; returns the state to restore if the removal
    /// cannot be saved.
    fn remove_unsaved(
        &mut self,
        source: &PlaylistItem,
        active: bool,
    ) -> Option<HistoryStoreSnapshot> {
        let before = self.snapshot();
        let key = source.history_key();
        if !self.data.remove(&key) {
            return None;
        }
        self.listable_paths.remove(&key);
        if active {
            self.recording_session.suppress(source);
        }
        self.dirty = true;
        Some(before)
    }

    /// Clear every entry and write the empty history to the file, returning how
    /// many entries went. Restores the full prior state if the write fails.
    ///
    /// `active_source` is what plays while the user clears. Clear promises that
    /// nothing playing comes back: its incidental saves (progress, end of file,
    /// per-file choices, bookmarks) stay out of History until an explicit reopen.
    /// Both shells pass their playing source, so the rule is the same on each
    /// (#1042). Clearing an empty history writes nothing, but still suppresses the
    /// playing source and counts as a clear for [`HistoryStore::was_cleared`].
    pub fn clear_persisted(&mut self, active_source: Option<&PlaylistItem>) -> io::Result<usize> {
        let removed = self.data.files.len();
        let Some(before) = self.clear_unsaved(active_source) else {
            self.cleared = true;
            return Ok(0);
        };
        self.commit(before)?;
        Ok(removed)
    }

    /// Clear every entry in memory and persist the empty history through
    /// `write`. Restores the full prior state if `write` fails. Suppresses
    /// incidental saves for `active_source` until an explicit reopen, as
    /// [`HistoryStore::clear_persisted`] does.
    pub(crate) fn clear_with(
        &mut self,
        active_source: Option<&PlaylistItem>,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(before) = self.clear_unsaved(active_source) else {
            return Ok(false);
        };
        self.commit_with(before, write)?;
        Ok(true)
    }

    /// [`HistoryStore::clear_persisted`] that hands the empty document to
    /// `write`: the same count, rollback and suppression.
    pub(crate) fn clear_counted_with(
        &mut self,
        active_source: Option<&PlaylistItem>,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<usize> {
        let removed = self.data.files.len();
        let Some(before) = self.clear_unsaved(active_source) else {
            self.cleared = true;
            return Ok(0);
        };
        self.commit_with(before, write)?;
        Ok(removed)
    }

    fn clear_unsaved(
        &mut self,
        active_source: Option<&PlaylistItem>,
    ) -> Option<HistoryStoreSnapshot> {
        if self.data.files.is_empty() && !self.read_failed {
            // Nothing to write, yet the playing source has not been recorded so
            // far and must not appear right after the user cleared (#1042).
            if let Some(source) = active_source {
                self.recording_session.suppress(source);
            }
            return None;
        }
        let before = self.snapshot();
        self.data.clear();
        self.listable_paths.clear();
        self.cleared = true;
        self.read_failed = false;
        if let Some(source) = active_source {
            self.recording_session.suppress(source);
        }
        self.dirty = true;
        Some(before)
    }

    /// Prune entries strictly older than `days` and persist through `write`.
    /// Restores the full prior state if `write` fails.
    pub(crate) fn prune_older_than_with(
        &mut self,
        days: i64,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<usize> {
        let Some((removed, before)) = self.prune_unsaved(days) else {
            return Ok(0);
        };
        self.commit_with(before, write)?;
        Ok(removed)
    }

    /// Prune entries strictly older than `days` and persist directly to the
    /// backing file (on startup, before a writer thread takes the file over, and
    /// in the GTK shell, which writes the file itself). Restores the full prior
    /// state if the write fails.
    pub fn prune_older_than_persisted(&mut self, days: i64) -> io::Result<usize> {
        let Some((removed, before)) = self.prune_unsaved(days) else {
            return Ok(0);
        };
        self.commit(before)?;
        Ok(removed)
    }

    fn prune_unsaved(&mut self, days: i64) -> Option<(usize, HistoryStoreSnapshot)> {
        let before = self.snapshot();
        let removed = self.data.prune_older_than(self.now_unix(), days);
        if removed == 0 {
            return None;
        }
        self.listable_paths
            .retain(|path| self.data.files.contains_key(path));
        self.dirty = true;
        Some((removed, before))
    }

    /// Read the file again after it could not be read, keeping this session's
    /// write guards (removed sources stay suppressed). Changes not yet saved
    /// are dropped with the old document. A history without a file, or whose
    /// file a writer thread owns, stays as it is.
    pub fn retry_read(&mut self) {
        let Some(path) = self.file.as_ref().map(|file| file.path.clone()) else {
            return;
        };
        let recording_session = std::mem::take(&mut self.recording_session);
        *self = Self::open_path_with_clock(path, self.clock);
        self.recording_session = recording_session;
    }

    /// Write what changed since `before` to the file; restore `before` if that
    /// fails.
    fn commit(&mut self, before: HistoryStoreSnapshot) -> io::Result<()> {
        if let Err(error) = self.save() {
            self.restore(before);
            return Err(error);
        }
        Ok(())
    }

    /// Hand what changed since `before` to `write`; restore `before` if that
    /// fails.
    fn commit_with(
        &mut self,
        before: HistoryStoreSnapshot,
        write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Err(error) = self.take_unsaved().and_then(|document| match document {
            Some(document) => write(document),
            None => Ok(()),
        }) {
            self.restore(before);
            return Err(error);
        }
        Ok(())
    }

    /// Write the document if anything changed since the last save.
    pub fn save(&mut self) -> io::Result<()> {
        let Some(document) = self.take_unsaved()? else {
            return Ok(());
        };
        if let Some(file) = self.file.as_mut()
            && let Err(error) = file.write(&document)
        {
            self.dirty = true;
            return Err(error);
        }
        Ok(())
    }

    /// The document to write if anything changed since it was last taken; the
    /// store counts as saved from then on.
    pub(crate) fn take_unsaved(&mut self) -> io::Result<Option<Vec<u8>>> {
        if !self.dirty {
            return Ok(None);
        }
        let document = serde_json::to_vec_pretty(&self.data).map_err(io::Error::other)?;
        self.dirty = false;
        Ok(Some(document))
    }

    /// A document taken with [`HistoryStore::take_unsaved`] was not written:
    /// the next save writes the history again.
    pub(crate) fn mark_unsaved(&mut self) {
        self.dirty = true;
    }

    /// Hand the file over to whoever writes it from now on; the store then keeps
    /// the history in memory only.
    pub(crate) fn take_file(&mut self) -> Option<HistoryFile> {
        self.file.take()
    }

    /// Take back the file a stopped writer held.
    pub(crate) fn put_file(&mut self, file: HistoryFile) {
        self.file = Some(file);
    }

    fn write_mode(&self, source: &PlaylistItem, private_session: bool) -> HistoryWriteMode {
        self.recording_session.write_mode(source, private_session)
    }

    fn snapshot(&self) -> HistoryStoreSnapshot {
        HistoryStoreSnapshot {
            data: self.data.clone(),
            listable_paths: self.listable_paths.clone(),
            recording_session: self.recording_session.clone(),
            dirty: self.dirty,
            read_failed: self.read_failed,
            cleared: self.cleared,
        }
    }

    fn restore(&mut self, snapshot: HistoryStoreSnapshot) {
        self.data = snapshot.data;
        self.listable_paths = snapshot.listable_paths;
        self.recording_session = snapshot.recording_session;
        self.dirty = snapshot.dirty;
        self.read_failed = snapshot.read_failed;
        self.cleared = snapshot.cleared;
    }
}

/// What an open restores from the history: see [`HistoryStore::restore_for_open`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenRestore {
    /// Where to start (seconds), or `None` for the beginning.
    pub resume_from: Option<f64>,
    /// The tracks, delays, speed, volume and geometry remembered for the media.
    pub choices: Option<Preferences>,
}

/// One row of the History page.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPageRow {
    pub item: HistoryItem,
    /// The media can be opened: a URL, a network location, or a local file
    /// that is still there. A local file that is gone stays listed as missing.
    pub available: bool,
}

/// How long the opening of the history waits for the disk to say which files are there. One that
/// is awake answers for all of them in less; a silent one must not keep the window away.
const FILES_WAIT: Duration = Duration::from_millis(200);

/// Entries that an M3U file once named with `..` move to the name their file has now,
/// joining the entry already there. Looks at the disk only if there are such entries,
/// and waits only briefly; the others stay for a later start. True if any moved.
fn drop_parent_steps(data: &mut History) -> bool {
    let mut paths: Vec<(String, PathBuf)> = data
        .files
        .keys()
        .filter(|key| key.contains(".."))
        .filter_map(|key| match PlaylistItem::from_history_key(key) {
            PlaylistItem::Local(path) => Some((key.clone(), path)),
            PlaylistItem::Url(_) => None,
        })
        .collect();
    let written: Vec<PathBuf> = paths.iter().map(|(_, path)| path.clone()).collect();
    let wait = okp_core::parent_steps::wait(cfg!(test));
    okp_core::parent_steps::drop_parent_steps(paths.iter_mut().map(|(_, path)| path), wait);
    let mut moved = false;
    for ((old, path), written) in paths.into_iter().zip(written) {
        if path == written {
            continue;
        }
        let new = PlaylistItem::Local(path).history_key();
        let is_hidden = |key: &str| {
            data.files
                .get(key)
                .is_none_or(|entry| entry.view.hidden_from_history)
        };
        let hidden = is_hidden(&old) && is_hidden(&new);
        if data.relocate(&old, &new) {
            // Nobody went looking for this file: a row that was hidden stays hidden.
            if let Some(entry) = data.files.get_mut(&new) {
                entry.view.hidden_from_history = hidden;
            }
            moved = true;
        }
    }
    moved
}

struct HistoryStoreSnapshot {
    data: History,
    listable_paths: BTreeSet<String>,
    recording_session: HistoryRecordingSession,
    dirty: bool,
    read_failed: bool,
    cleared: bool,
}

/// The history file on disk.
#[derive(Debug)]
pub(crate) struct HistoryFile {
    path: PathBuf,
    /// The file was there when the history was opened but could not be read:
    /// move it aside before writing over it.
    unread: bool,
    /// Where it was moved.
    kept: Option<PathBuf>,
}

impl HistoryFile {
    /// Where the unreadable file was moved, once it has been.
    pub(crate) fn kept(&self) -> Option<&Path> {
        self.kept.as_deref()
    }

    /// Replace the file with `document`. A file that could not be read is moved
    /// aside first; if that fails, nothing is written.
    pub(crate) fn write(&mut self, document: &[u8]) -> io::Result<()> {
        if self.unread {
            self.kept = keep_aside(&self.path, unix_now())?;
            self.unread = false;
        }
        write_atomically(&self.path, document, |file, bytes| file.write_all(bytes))
    }
}

/// Rename `path` to `<name>.unreadable-<unix>` (with a counter if that is
/// taken) and return the new path, or `None` if `path` is gone.
fn keep_aside(path: &Path, unix: i64) -> io::Result<Option<PathBuf>> {
    let name = path
        .file_name()
        .map_or_else(|| HISTORY_FILE_NAME.into(), |name| name.to_string_lossy());
    let mut attempt = 0_u32;
    let kept = loop {
        let suffix = if attempt == 0 {
            String::new()
        } else {
            format!("-{attempt}")
        };
        let candidate = path.with_file_name(format!("{name}.unreadable-{unix}{suffix}"));
        if candidate.symlink_metadata().is_err() {
            break candidate;
        }
        attempt += 1;
    };
    match fs::rename(path, &kept) {
        Ok(()) => Ok(Some(kept)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Replace `path` with `bytes` so that a reader sees either the old file or the
/// new one, never a part of either: `write` fills a temporary file next to it,
/// which is flushed to disk and then renamed over `path`. On failure the
/// temporary file is removed and `path` is untouched.
fn write_atomically(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    let result = File::create(&temporary).and_then(|mut file| {
        write(&mut file, bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
fn is_history_path_listable(path: &str) -> bool {
    media_is_there(path) == Some(true)
}

/// Whether the media of a history key can be opened: a URL, a network location, or a local file
/// that is there. `None` when the disk cannot say: it answered with an error, as a share does whose
/// server is gone, and that is no word about the file. Looks for the file, which can take long.
#[must_use]
pub fn media_is_there(path: &str) -> Option<bool> {
    let local = PlaylistItem::from_history_key(path);
    if let PlaylistItem::Local(local) = local
        && local.as_os_str().to_str().is_none()
    {
        // A path that is not UTF-8, keyed exactly (#1056). A network share is listed
        // without probing it, as for any other path.
        if okp_core::network_path::is_network(&local.to_string_lossy(), |_| None) {
            return Some(true);
        }
        return file_is_there(&local);
    }
    if path.contains("://") || okp_core::network_path::is_network(path, |_| None) {
        return Some(true);
    }
    file_is_there(Path::new(path))
}

/// `None` when the disk answers with an error, which is no word about the file.
pub(super) fn file_is_there(file: &Path) -> Option<bool> {
    match fs::metadata(file) {
        Ok(metadata) => Some(metadata.is_file()),
        Err(error) => match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Some(false),
            _ => None,
        },
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

/// A history path that no system can create: its parent is a file, this test binary.
#[cfg(test)]
pub(super) fn unwritable_path() -> PathBuf {
    std::env::current_exe()
        .expect("the test binary has a path")
        .join("history.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_test_fixtures::unique_temp_dir;

    fn local(path: &str) -> PlaylistItem {
        PlaylistItem::Local(PathBuf::from(path))
    }

    fn store() -> HistoryStore {
        HistoryStore::in_memory()
    }

    /// A store whose path cannot be written, so every `save()` errors deterministically
    /// without touching the real filesystem.
    fn unwritable_store() -> HistoryStore {
        HistoryStore::with_data(Some(super::unwritable_path()), History::default(), unix_now)
    }

    fn record(
        history: &mut HistoryStore,
        path: &str,
        position: f64,
        duration: f64,
        finished: bool,
    ) {
        history.record_source_with_title(
            &local(path),
            position,
            duration,
            finished,
            false,
            HistoryTitleUpdate::Preserve,
        );
    }

    #[test]
    fn returns_resume_position_for_middle_of_file() {
        let mut history = store();
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        assert_eq!(
            history.resume_position_for_source(&local("/media/movie.mkv")),
            Some(120.0)
        );
    }

    #[test]
    fn skips_resume_in_first_five_percent() {
        let mut history = store();
        record(&mut history, "/media/movie.mkv", 30.0, 600.0, false);
        assert_eq!(
            history.resume_position_for_source(&local("/media/movie.mkv")),
            None
        );
    }

    #[test]
    fn marking_finished_clears_the_resume_position_without_a_final_sample() {
        // The shell reaches end of file with no position to report; the store must still
        // stop the next open from resuming, and must persist that.
        let mut history = store();
        let source = local("/media/movie.mkv");
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.dirty = false;

        assert_eq!(history.mark_source_finished(&source, false), Some(600.0));
        assert_eq!(history.resume_position_for_source(&source), None);
        assert!(history.is_dirty());
    }

    #[test]
    fn marking_finished_reports_nothing_for_an_unknown_file() {
        let mut history = store();
        assert_eq!(
            history.mark_source_finished(&local("/media/never-seen.mkv"), false),
            None
        );
    }

    #[test]
    fn a_private_session_marks_nothing_finished() {
        let mut history = store();
        let source = local("/media/movie.mkv");
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);

        assert_eq!(history.mark_source_finished(&source, true), None);
        assert_eq!(history.resume_position_for_source(&source), Some(120.0));
    }

    #[test]
    fn skips_resume_after_finished_file() {
        let mut history = store();
        record(&mut history, "/media/movie.mkv", 599.0, 600.0, true);
        assert_eq!(
            history.resume_position_for_source(&local("/media/movie.mkv")),
            None
        );
    }

    #[test]
    fn preserves_preferences_when_progress_is_updated() {
        let mut history = store();
        let source = local("/media/movie.mkv");
        let preferences = Preferences {
            subtitle_enabled: Some(true),
            subtitle_track_id: Some(3),
            subtitle_delay: Some(0.25),
            ..Preferences::default()
        };

        history.record_source_preferences(&source, preferences.clone(), false);
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);

        assert_eq!(
            history.playback_preferences_for_source(&source),
            Some(preferences)
        );
    }

    #[test]
    fn resolved_nfo_title_flows_to_recents_and_completed_miss_restores_fallback() {
        let mut history = store();
        let source = local("/media/Movie.mkv");
        let mut sample = |position: f64, title: HistoryTitleUpdate| {
            history.record_source_with_title(&source, position, 600.0, false, false, title);
            history.search("")[0].title.clone()
        };

        assert_eq!(
            sample(
                120.0,
                HistoryTitleUpdate::Set("Curated Movie Title".to_owned())
            ),
            "Curated Movie Title"
        );
        // A save while the next read is still pending preserves the last known title.
        assert_eq!(
            sample(130.0, HistoryTitleUpdate::Preserve),
            "Curated Movie Title"
        );
        // Once discovery completes with no usable sidecar, recents return to the
        // existing filename-stem fallback instead of retaining stale metadata.
        assert_eq!(sample(140.0, HistoryTitleUpdate::Clear), "Movie");
    }

    #[test]
    fn merges_preference_updates_without_clearing_unrelated_fields() {
        let mut history = store();
        let source = local("/media/movie.mkv");

        history.record_source_preferences(
            &source,
            Preferences {
                audio_enabled: Some(true),
                audio_track_id: Some(1),
                secondary_subtitle_enabled: Some(true),
                secondary_subtitle_track_id: Some(4),
                subtitle_delay: Some(0.25),
                speed: Some(0.75),
                volume: Some(60.0),
                ..Preferences::default()
            },
            false,
        );
        history.record_source_preferences(
            &source,
            Preferences {
                subtitle_enabled: Some(false),
                subtitle_scale: Some(1.2),
                ..Preferences::default()
            },
            false,
        );

        assert_eq!(
            history.playback_preferences_for_source(&source),
            Some(Preferences {
                audio_enabled: Some(true),
                audio_track_id: Some(1),
                subtitle_enabled: Some(false),
                secondary_subtitle_enabled: Some(true),
                secondary_subtitle_track_id: Some(4),
                subtitle_delay: Some(0.25),
                subtitle_scale: Some(1.2),
                speed: Some(0.75),
                volume: Some(60.0),
                ..Preferences::default()
            })
        );
    }

    #[test]
    fn per_file_video_geometry_persists_through_the_shared_history_path() {
        use okp_core::video_geometry::{VideoAspect, VideoGeometry};

        let mut history = store();
        let source = local("/media/movie.mkv");
        let geometry = VideoGeometry {
            aspect: VideoAspect::Cinema,
            zoom: 1.5,
            pan_x: -0.2,
            pan_y: 0.1,
            rotation_degrees: 90,
            fill_screen: true,
            deinterlace: true,
        };

        history.record_source_preferences(
            &source,
            Preferences {
                video_geometry: Some(geometry),
                ..Preferences::default()
            },
            false,
        );
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);

        assert_eq!(
            history
                .playback_preferences_for_source(&source)
                .and_then(|preferences| preferences.video_geometry),
            Some(geometry)
        );
    }

    #[test]
    fn recording_progress_preserves_bookmarks() {
        let mut history = store();
        let key = "/media/movie.mkv";
        // A bookmark the Linux build wrote; this store does not add them yet.
        history
            .data
            .files
            .entry(key.to_owned())
            .or_default()
            .bookmarks
            .push(42.0);

        record(&mut history, key, 120.0, 600.0, false);

        assert_eq!(history.data.files[key].bookmarks, vec![42.0]);
        assert_eq!(history.resume_position_for_source(&local(key)), Some(120.0));
    }

    #[test]
    fn add_and_remove_bookmarks_round_trip_and_sort() {
        let mut history = store();
        let source = local("/media/movie.mkv");

        for (time, expected) in [
            (100.0, HistoryWriteResult::Changed),
            (10.0, HistoryWriteResult::Changed),
            // A near-duplicate within half a second is refused.
            (100.2, HistoryWriteResult::Unchanged),
        ] {
            assert_eq!(
                history
                    .add_bookmark_persisted(&source, time, None, false)
                    .expect("an in-memory history saves"),
                expected
            );
        }
        assert_eq!(history.bookmarks(&source), vec![10.0, 100.0]);

        assert!(history.remove_bookmark_persisted(&source, 10.0).unwrap());
        assert!(!history.remove_bookmark_persisted(&source, 555.0).unwrap());
        assert_eq!(history.bookmarks(&source), vec![100.0]);
    }

    #[test]
    fn a_private_session_adds_no_bookmark_but_removes_one() {
        let mut history = store();
        let source = local("/media/movie.mkv");
        history
            .add_bookmark_persisted(&source, 42.0, None, false)
            .unwrap();

        assert_eq!(
            history
                .add_bookmark_persisted(&source, 90.0, None, true)
                .unwrap(),
            HistoryWriteResult::Suppressed
        );
        assert!(history.remove_bookmark_persisted(&source, 42.0).unwrap());
        assert!(history.bookmarks(&source).is_empty());
    }

    #[test]
    fn add_bookmark_persisted_rolls_back_when_the_save_fails() {
        let mut history = unwritable_store();
        let source = local("/media/movie.mkv");

        let error = history
            .add_bookmark_persisted(&source, 42.0, None, false)
            .expect_err("save must fail on an unwritable path");
        assert!(!error.to_string().is_empty());
        // The mark must not linger in memory once the write that would have persisted it
        // failed - otherwise the UI reports success for a change that vanishes on restart.
        assert!(history.bookmarks(&source).is_empty());
        assert!(history.search_including_missing("").is_empty());
    }

    #[test]
    fn remove_bookmark_persisted_rolls_back_when_the_save_fails() {
        let mut history = unwritable_store();
        let source = local("/media/movie.mkv");
        // Seed a mark without a save so the failing removal can be exercised.
        assert_eq!(
            history.add_bookmark_unsaved(&source, 42.0, None, false).0,
            HistoryWriteResult::Changed
        );

        history
            .remove_bookmark_persisted(&source, 42.0)
            .expect_err("save must fail on an unwritable path");
        // The mark survives on disk, so it must survive in memory too; dropping it only
        // in memory would make it reappear on the next launch.
        assert_eq!(history.bookmarks(&source), vec![42.0]);
    }

    #[test]
    fn persisted_bookmark_helpers_skip_the_save_when_nothing_changes() {
        let mut history = unwritable_store();
        let source = local("/media/movie.mkv");
        history.add_bookmark_unsaved(&source, 42.0, None, false);

        // A duplicate add and a no-match remove change nothing, so no save is attempted
        // and the unwritable path is never reached.
        assert_eq!(
            history
                .add_bookmark_persisted(&source, 42.2, None, false)
                .ok(),
            Some(HistoryWriteResult::Unchanged)
        );
        assert_eq!(
            history.remove_bookmark_persisted(&source, 900.0).ok(),
            Some(false)
        );
        assert_eq!(history.bookmarks(&source), vec![42.0]);
    }

    #[test]
    fn clear_removes_progress_preferences_bookmarks_and_chapters() {
        let mut history = store();
        let source = local("/media/movie.mkv");
        let key = source.history_key();

        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.record_source_preferences(
            &source,
            Preferences {
                speed: Some(1.25),
                ..Preferences::default()
            },
            false,
        );
        history
            .add_bookmark_persisted(&source, 42.0, None, false)
            .unwrap();
        history
            .data
            .files
            .get_mut(&key)
            .expect("current file entry")
            .chapters
            .push(okp_core::history::ChapterMark {
                time: 75.0,
                title: "Scene".to_owned(),
            });

        assert_eq!(history.clear_persisted(None).unwrap(), 1);

        assert_eq!(history.resume_position_for_source(&source), None);
        assert_eq!(history.playback_preferences_for_source(&source), None);
        assert!(history.bookmarks(&source).is_empty());
        assert!(!history.data.files.contains_key(&key));
        assert!(history.was_cleared());
        assert!(!history.read_failed());
        // Without an active source nothing is suppressed: the next sample records again.
        record(&mut history, "/media/movie.mkv", 130.0, 600.0, false);
        assert_eq!(history.resume_position_for_source(&source), Some(130.0));
    }

    #[test]
    #[cfg(unix)]
    fn entries_named_with_parent_steps_join_the_file_they_name() {
        let dir = unique_temp_dir("okp-session-history-steps");
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("lists")).unwrap();
        fs::create_dir_all(root.join("disk/films")).unwrap();
        std::os::unix::fs::symlink(root.join("disk/films"), root.join("link")).unwrap();
        let name = |name: &str| root.join(name).to_str().unwrap().to_owned();
        let path = root.join("history.json");
        let mut history = HistoryStore::open_path(path.clone());
        for (file, position) in [
            ("lists/../a.mkv", 300.0),
            ("a.mkv", 60.0),
            ("link/../film.mkv", 200.0),
            ("film.mkv", 100.0),
            ("gone/../c.mkv", 150.0),
            ("lists/../hidden.mkv", 250.0),
        ] {
            record(&mut history, &name(file), position, 600.0, false);
        }
        let hidden = name("lists/../hidden.mkv");
        let entry = history.data.files.get_mut(&hidden).unwrap();
        entry.view.hidden_from_history = true;
        history.save().unwrap();

        let mut history = HistoryStore::open_path(path.clone());
        let place = |history: &HistoryStore, file: &str| {
            history.resume_position_for_source(&local(&name(file)))
        };
        assert_eq!(place(&history, "a.mkv"), Some(300.0));
        assert_eq!(place(&history, "lists/../a.mkv"), None);
        assert_eq!(place(&history, "disk/film.mkv"), Some(200.0));
        assert_eq!(place(&history, "film.mkv"), Some(100.0));
        assert_eq!(place(&history, "gone/../c.mkv"), Some(150.0));
        assert_eq!(place(&history, "c.mkv"), None, "never guessed");
        assert!(
            history.data.files[&name("hidden.mkv")]
                .view
                .hidden_from_history
        );
        assert_eq!(history.entry_count(), 5);

        // Written once; the next start finds nothing to move.
        history.save().unwrap();
        let history = HistoryStore::open_path(path);
        assert_eq!(history.entry_count(), 5);
        assert!(!history.is_dirty());
    }

    #[test]
    fn clearing_while_a_file_plays_keeps_it_out_until_an_explicit_reopen() {
        // #1042: one rule for both shells. Clear promises an empty History, so the
        // source that plays is not recorded again by its incidental saves.
        let root = unique_temp_dir("okp-session-history-clear-active");
        let history_path = root.path().join("history.json");
        let playing = local("/media/movie.mkv");
        let other = local("/media/other.mkv");
        let mut history = HistoryStore::open_path(history_path.clone());
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        record(&mut history, "/media/other.mkv", 60.0, 600.0, false);
        history.save().expect("seed persisted history");

        assert_eq!(history.clear_persisted(Some(&playing)).unwrap(), 2);
        assert!(history.is_source_suppressed(&playing));
        assert!(!history.is_source_suppressed(&other));

        // The periodic progress save, the per-file choices, a bookmark and end of file.
        let title = || HistoryTitleUpdate::Preserve;
        history.record_sample(&playing, Some((130.0, 600.0)), false, title());
        history.record_source_preferences(
            &playing,
            Preferences {
                subtitle_delay: Some(0.5),
                ..Preferences::default()
            },
            false,
        );
        history.add_bookmark_unsaved(&playing, 42.0, None, false);
        history.mark_source_finished(&playing, false);
        // An automatic reload (repeat, auto-advance) is not an explicit reopen.
        history.begin_source_open(&playing, HistoryOpenIntent::Automatic);
        history.record_sample(&playing, Some((10.0, 600.0)), false, title());
        history.save().expect("save after clear");
        assert_eq!(history.entry_count(), 0);
        assert_eq!(
            HistoryStore::open_path(history_path.clone()).entry_count(),
            0
        );

        // Another file still records.
        history.record_sample(&other, Some((90.0, 600.0)), false, title());
        assert_eq!(history.resume_position_for_source(&other), Some(90.0));

        // The user opens the cleared file again: it records from then on.
        history.begin_source_open(&playing, HistoryOpenIntent::Explicit);
        history.record_sample(&playing, Some((140.0, 600.0)), false, title());
        history.save().expect("save after reopen");
        assert_eq!(
            HistoryStore::open_path(history_path).resume_position_for_source(&playing),
            Some(140.0)
        );
    }

    #[test]
    fn clearing_an_empty_history_still_keeps_the_playing_file_out() {
        // The file plays but has not been saved yet (the first progress save comes
        // later): Clear reports nothing to remove and still keeps it out (#1042).
        let mut history = unwritable_store();
        let playing = local("/media/movie.mkv");

        assert_eq!(history.clear_persisted(Some(&playing)).ok(), Some(0));
        assert!(history.is_source_suppressed(&playing));
        history.record_sample(
            &playing,
            Some((15.0, 600.0)),
            false,
            HistoryTitleUpdate::Preserve,
        );
        assert_eq!(history.entry_count(), 0);
    }

    #[test]
    fn clearing_an_empty_history_writes_nothing_and_still_counts_as_a_clear() {
        let mut history = unwritable_store();

        assert_eq!(history.clear_persisted(None).ok(), Some(0));
        assert!(history.was_cleared());
    }

    #[test]
    fn persisted_clear_rolls_back_everything_when_the_save_fails() {
        let mut history = unwritable_store();
        let source = local("/media/movie.mkv");
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.add_bookmark_unsaved(&source, 42.0, None, false);

        history
            .clear_persisted(Some(&source))
            .expect_err("save must fail on an unwritable path");

        assert_eq!(history.resume_position_for_source(&source), Some(120.0));
        assert_eq!(history.bookmarks(&source), vec![42.0]);
        assert!(!history.was_cleared());
        assert!(!history.is_source_suppressed(&source));
    }

    #[test]
    fn persisted_retention_rolls_back_when_the_save_fails() {
        let mut history = unwritable_store();
        let source = local("/media/old.mkv");
        record(&mut history, "/media/old.mkv", 120.0, 600.0, false);
        history
            .data
            .files
            .get_mut(&source.history_key())
            .expect("old entry")
            .updated_at_unix = 1;

        history
            .prune_older_than_persisted(7)
            .expect_err("save must fail on an unwritable path");

        assert_eq!(history.resume_position_for_source(&source), Some(120.0));
    }

    #[test]
    fn retry_read_reads_the_file_again_and_keeps_removal_guards() {
        let root = unique_temp_dir("okp-session-history-retry-read");
        let path = root.path().join("history.json");
        fs::write(&path, b"not json").expect("corrupt fixture");
        let removed = PlaylistItem::Url("https://example.test/removed".to_owned());
        let mut history = HistoryStore::open_path(path.clone());
        assert!(history.read_failed());
        history.suppress_source(&removed);

        // Another process (or the user) repairs the file.
        let mut repaired = HistoryStore::open_path(root.path().join("repaired.json"));
        record(&mut repaired, "/media/movie.mkv", 120.0, 600.0, false);
        repaired.save().expect("write the repaired document");
        fs::rename(root.path().join("repaired.json"), &path).expect("put it in place");

        history.retry_read();
        assert!(!history.read_failed());
        assert_eq!(
            history.resume_position_for_source(&local("/media/movie.mkv")),
            Some(120.0)
        );
        assert!(history.is_source_suppressed(&removed));
        history.record_source_opened(&removed, None, false, HistoryTitleUpdate::Preserve);
        assert_eq!(history.entry_count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_drive_that_answers_with_an_error_keeps_its_films_listed() {
        let root = unique_temp_dir("okp-session-history-error");
        let [broken, gone] = ["broken.mkv", "gone.mkv"].map(|name| root.path().join(name));
        std::os::unix::fs::symlink(&broken, &broken).expect("a link to itself");
        let mut data = History::default();
        for path in [&broken, &gone] {
            data.files
                .insert(path.to_string_lossy().into_owned(), Default::default());
        }
        let mut history = HistoryStore::with_data(None, data, unix_now);
        // A busy machine may answer after the opening.
        if let Some(files) = &history.files {
            assert!(files.settle(Duration::from_secs(20)));
        }
        history.take_file_answers();
        assert!(history.is_listed(&broken.to_string_lossy()));
        assert!(!history.is_listed(&gone.to_string_lossy()));
    }

    /// #1650: with a drive that hangs the player did not show a window at all.
    #[test]
    fn a_silent_drive_keeps_nobody_waiting_and_answers_later() {
        use std::sync::{Mutex, mpsc};

        let [gone, there, opened] =
            ["gone", "there", "opened"].map(|name| format!("/okp-test-silent/{name}.mkv"));
        let mut data = History::default();
        for path in [&gone, &there, &opened] {
            let entry = okp_core::history::FileEntry {
                position: 120.0,
                duration: 600.0,
                updated_at_unix: 10,
                ..Default::default()
            };
            data.files.insert(path.clone(), entry);
        }
        let (drive, silent) = mpsc::channel::<()>();
        let silent = Mutex::new(silent);
        let files = DiskQuestions::new(move |key: &String| {
            if key.starts_with("/okp-test-silent") {
                let _ = silent.lock().unwrap().recv_timeout(Duration::from_secs(60));
            }
            key.contains("there")
        });
        let started = std::time::Instant::now();
        let wait = Duration::from_millis(50);
        let mut history = HistoryStore::asking(None, data, unix_now, files, wait);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "it waited for the drive"
        );
        // Nobody can say yet that they are gone.
        for path in [&gone, &there, &opened] {
            assert!(history.is_listed(path), "{path}");
        }
        assert!(!history.take_file_answers());

        // Opened meanwhile, so it is there, whatever the drive says about before.
        record(&mut history, &opened, 200.0, 600.0, false);
        let (wake, woken) = mpsc::channel();
        history.set_files_waker(std::sync::Arc::new(move || {
            let _ = wake.send(());
        }));
        drop(drive);
        woken
            .recv_timeout(Duration::from_secs(20))
            .expect("the drive answered");
        assert!(
            history
                .files
                .as_ref()
                .unwrap()
                .settle(Duration::from_secs(20))
        );
        assert!(history.take_file_answers());
        assert!(!history.take_file_answers(), "said once");
        assert!(!history.is_listed(&gone));
        assert!(history.is_listed(&there) && history.is_listed(&opened));
        assert_eq!(history.entry_count(), 3, "nothing is forgotten");
    }

    #[test]
    fn page_rows_keep_missing_media_listed_and_marked() {
        let root = unique_temp_dir("okp-session-history-page-rows");
        let present = root.path().join("present.mkv");
        fs::write(&present, b"media").expect("media fixture");
        let gone = root.path().join("gone.mkv");
        let url = "https://example.test/watch?id=1";
        let mut data = History::default();
        for (path, updated_at_unix) in [
            (gone.to_string_lossy().into_owned(), 30),
            (present.to_string_lossy().into_owned(), 20),
            (url.to_owned(), 10),
        ] {
            data.files.insert(
                path,
                okp_core::history::FileEntry {
                    position: 120.0,
                    duration: 600.0,
                    updated_at_unix,
                    ..Default::default()
                },
            );
        }
        // As opened from disk: which media is there is decided when the file loads.
        let history = HistoryStore::with_data(None, data, unix_now);

        let (rows, has_more) = history.page_rows("", None, is_history_path_listable);
        let rows: Vec<_> = rows
            .iter()
            .map(|row| (row.item.path.clone(), row.available))
            .collect();
        assert_eq!(
            rows,
            vec![
                (gone.to_string_lossy().into_owned(), false),
                (present.to_string_lossy().into_owned(), true),
                (url.to_owned(), true),
            ]
        );
        assert!(!has_more);
        // The listings that hide missing media still do.
        assert_eq!(history.search("").len(), 2);

        let (window, has_more) = history.page_rows("", Some(2), is_history_path_listable);
        assert_eq!(window.len(), 2);
        assert!(has_more);
        let (found, _) = history.page_rows("gone", None, is_history_path_listable);
        assert_eq!(found.len(), 1);
        assert!(!found[0].available);
    }

    #[test]
    fn an_open_restores_position_and_choices_unless_the_session_is_private() {
        let mut history = store();
        let source = local("/media/movie.mkv");
        let choices = Preferences {
            audio_track_id: Some(2),
            audio_enabled: Some(true),
            speed: Some(1.25),
            ..Preferences::default()
        };
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.record_source_preferences(&source, choices.clone(), false);

        assert_eq!(
            history.restore_for_open(&source, false, true),
            OpenRestore {
                resume_from: Some(120.0),
                choices: Some(choices.clone()),
            }
        );
        // The resume setting turns off resuming only; remembered choices still apply.
        assert_eq!(
            history.restore_for_open(&source, false, false),
            OpenRestore {
                resume_from: None,
                choices: Some(choices),
            }
        );
        // A private session restores nothing, whatever the setting.
        assert_eq!(
            history.restore_for_open(&source, true, true),
            OpenRestore::default()
        );
        assert_eq!(
            history.restore_for_open(&local("/media/never-seen.mkv"), false, true),
            OpenRestore::default()
        );
    }

    #[test]
    fn a_progress_sample_records_where_the_media_is_or_that_a_url_opened() {
        let mut history = store();
        let movie = local("/media/movie.mkv");
        let live = PlaylistItem::Url("https://example.test/live".to_owned());
        let title = || HistoryTitleUpdate::Preserve;

        // A position before the start is held at the start.
        history.record_sample(&movie, Some((-5.0, 600.0)), false, title());
        assert_eq!(history.data.files[&movie.history_key()].position, 0.0);
        history.record_sample(&movie, Some((120.0, 600.0)), false, title());
        assert_eq!(history.resume_position_for_source(&movie), Some(120.0));

        // No usable duration: a local file records nothing new.
        for sample in [None, Some((130.0, 0.0)), Some((f64::NAN, 600.0))] {
            history.record_sample(&movie, sample, false, title());
            assert_eq!(history.resume_position_for_source(&movie), Some(120.0));
        }

        // ...but a URL is still listed as opened, as a live stream never reports one.
        history.record_sample(&live, None, false, title());
        assert_eq!(history.search("").len(), 2);

        // A private session records nothing at all.
        let private = PlaylistItem::Url("https://example.test/private".to_owned());
        history.record_sample(&private, Some((60.0, 600.0)), true, title());
        history.record_sample(&private, None, true, title());
        assert_eq!(history.entry_count(), 2);
    }

    #[test]
    fn history_path_listability_hides_missing_local_files_but_keeps_remote_media() {
        let existing = std::env::current_exe().expect("test executable path");

        assert!(is_history_path_listable(&existing.to_string_lossy()));
        // An error is no word about the file.
        #[cfg(unix)]
        {
            let root = unique_temp_dir("okp-session-history-loop");
            let broken = root.path().join("loop.mkv");
            std::os::unix::fs::symlink(&broken, &broken).expect("a link to itself");
            assert_eq!(media_is_there(&broken.to_string_lossy()), None);
            assert!(!is_history_path_listable(&broken.to_string_lossy()));
        }
        assert!(!is_history_path_listable(
            "/definitely/missing/ok-player-history-test.mkv"
        ));
        assert!(is_history_path_listable("https://example.com/movie.mkv"));
        assert!(is_history_path_listable(r"\\server\share\movie.mkv"));
    }

    /// #1056: a local path that is not UTF-8 (possible on Linux; APFS refuses such names)
    /// keeps its exact bytes through a save and a reload, so History reopens the real file,
    /// resumes it and lists it; two names that differ only in those bytes stay apart; and a
    /// document written before, with the lossy key, still loads.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_local_path_round_trips_through_the_history_file() {
        use std::os::unix::ffi::OsStrExt;

        let root = unique_temp_dir("okp-session-history-non-utf8");
        let history_path = root.path().join("history.json");
        let folder = root.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir_all(&folder).expect("non-UTF-8 folder");
        let first = folder.join(std::ffi::OsStr::from_bytes(b"song\xe9.mkv"));
        let second = folder.join(std::ffi::OsStr::from_bytes(b"song\xe8.mkv"));
        for path in [&first, &second] {
            fs::write(path, b"media").expect("non-UTF-8 media fixture");
        }
        let first_source = PlaylistItem::Local(first.clone());
        let second_source = PlaylistItem::Local(second.clone());

        let mut history = HistoryStore::open_path(history_path.clone());
        for (source, position) in [(&first_source, 120.0), (&second_source, 240.0)] {
            history.record_source_opened(source, Some(600.0), false, HistoryTitleUpdate::Preserve);
            history.record_source_with_title(
                source,
                position,
                600.0,
                false,
                false,
                HistoryTitleUpdate::Preserve,
            );
        }
        history.save().expect("history saves");

        let raw = fs::read_to_string(&history_path).expect("history document");
        assert!(raw.contains("%E9"), "{raw}");
        let reloaded = HistoryStore::open_path(history_path.clone());
        assert_eq!(
            reloaded.resume_position_for_source(&first_source),
            Some(120.0)
        );
        assert_eq!(
            reloaded.resume_position_for_source(&second_source),
            Some(240.0)
        );
        let (rows, _) = reloaded.page_rows("", None, is_history_path_listable);
        let listed: Vec<_> = rows
            .iter()
            .map(|row| (row.item.source(), row.available, row.item.title.clone()))
            .collect();
        assert_eq!(listed.len(), 2);
        for source in [&first_source, &second_source] {
            assert!(
                listed.contains(&(source.clone(), true, "song\u{fffd}".to_owned())),
                "{listed:?}"
            );
        }

        // A deleted one is listed as missing, like any local file.
        fs::remove_file(&second).expect("remove fixture");
        let (rows, _) = reloaded.page_rows("", None, is_history_path_listable);
        let availability: Vec<_> = rows
            .iter()
            .map(|row| (row.item.source(), row.available))
            .collect();
        assert!(availability.contains(&(first_source.clone(), true)));
        assert!(availability.contains(&(second_source.clone(), false)));

        // A document from before #1056 keyed the same file by its lossy string: it loads,
        // and that row names a file that is not there.
        let lossy = first.to_string_lossy().into_owned();
        fs::write(
            &history_path,
            format!(
                r#"{{"version":2,"files":{{{}:{{"position":90.0,"duration":600.0,"finished":false,"updated_at_unix":1}}}}}}"#,
                serde_json::to_string(&lossy).unwrap()
            ),
        )
        .expect("old history document");
        let old = HistoryStore::open_path(history_path);
        assert!(!old.read_failed());
        let (rows, _) = old.page_rows("", None, is_history_path_listable);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item.path, lossy);
        assert!(!rows[0].available);
    }

    #[test]
    fn url_history_records_persists_lists_and_restores_original_load_identity() {
        let root = unique_temp_dir("okp-session-history-url");
        let history_path = root.path().join("history.json");
        let local_path = root.path().join("local-regression.mkv");
        fs::write(&local_path, b"fixture").expect("local history fixture");

        let finite_url = "https://example.com/watch?v=stable-id&token=required%2Fvalue#chapter";
        let resolved_cdn_url = "https://cdn.example.net/expiring/stream.m3u8?expires=1";
        let finite_source = PlaylistItem::Url(finite_url.to_owned());
        let live_source = PlaylistItem::Url("https://example.com/live/channel".to_owned());
        let private_source = PlaylistItem::Url("https://example.com/private".to_owned());
        let local_source = PlaylistItem::Local(local_path.clone());
        let mut history = HistoryStore::open_path(history_path.clone());

        history.record_source_opened(
            &finite_source,
            Some(600.0),
            false,
            HistoryTitleUpdate::Set("Stable page title".to_owned()),
        );
        history.record_source_with_title(
            &finite_source,
            120.0,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.record_source_with_title(
            &finite_source,
            180.0,
            600.0,
            false,
            false,
            HistoryTitleUpdate::Set("Updated page title".to_owned()),
        );
        // A private replay may neither change the prior row nor add a new one.
        history.record_source_with_title(
            &finite_source,
            300.0,
            600.0,
            false,
            true,
            HistoryTitleUpdate::Set("Private title".to_owned()),
        );
        history.record_source_opened(
            &private_source,
            Some(300.0),
            true,
            HistoryTitleUpdate::Set("Private source".to_owned()),
        );
        history.record_source_opened(
            &live_source,
            None,
            false,
            HistoryTitleUpdate::Set("Live channel".to_owned()),
        );
        history.record_source_with_title(
            &local_source,
            60.0,
            300.0,
            false,
            false,
            HistoryTitleUpdate::Set("Local regression".to_owned()),
        );
        history.save().expect("persist URL history");

        let reloaded = HistoryStore::open_path(history_path);
        let rows = reloaded.search("");
        assert_eq!(
            rows.len(),
            3,
            "duplicate and private opens must not add rows"
        );

        let finite = rows
            .iter()
            .find(|item| item.path == finite_url)
            .expect("finite URL row after restart");
        assert_eq!(finite.source(), finite_source);
        assert_eq!(finite.title, "Updated page title");
        assert_eq!(finite.position, 180.0);
        assert_eq!(finite.duration, 600.0);
        assert_eq!(
            reloaded.resume_position_for_source(&finite.source()),
            Some(180.0)
        );
        assert_ne!(finite.path, resolved_cdn_url);

        let live = rows
            .iter()
            .find(|item| item.source() == live_source)
            .expect("duration-unknown URL row after restart");
        assert_eq!(live.duration, 0.0);
        assert_eq!(live.progress, 0.0);
        assert_eq!(live.state_label, "Duration unknown");
        assert_eq!(reloaded.resume_position_for_source(&live.source()), None);

        let local = rows
            .iter()
            .find(|item| item.source() == local_source)
            .expect("local history row after URL changes");
        assert_eq!(local.position, 60.0);
        assert_eq!(local.duration, 300.0);
        assert!(!rows.iter().any(|item| item.source() == private_source));
    }

    #[test]
    fn local_and_url_removal_persist_without_touching_local_media() {
        let root = unique_temp_dir("okp-session-history-remove");
        let history_path = root.path().join("history.json");
        let media_path = root.path().join("keep-media.mkv");
        fs::write(&media_path, b"media fixture").expect("local media fixture");
        let local = PlaylistItem::Local(media_path.clone());
        let url = PlaylistItem::Url("https://example.test/watch?id=keep".to_owned());
        let mut history = HistoryStore::open_path(history_path.clone());
        history.record_source_with_title(
            &local,
            60.0,
            300.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.record_source_opened(&url, None, false, HistoryTitleUpdate::Preserve);
        history.save().expect("seed persisted history");

        assert!(
            history
                .remove_source_persisted(&local, false)
                .expect("persist local removal")
        );
        assert_eq!(
            fs::read(&media_path).ok().as_deref(),
            Some(b"media fixture".as_slice())
        );
        let reloaded = HistoryStore::open_path(history_path.clone());
        assert_eq!(
            reloaded
                .search("")
                .iter()
                .map(HistoryItem::source)
                .collect::<Vec<_>>(),
            vec![url.clone()]
        );

        assert!(
            history
                .remove_source_persisted(&url, false)
                .expect("persist URL removal")
        );
        assert!(HistoryStore::open_path(history_path).search("").is_empty());
        assert!(media_path.is_file());
    }

    #[test]
    fn failed_removal_save_restores_record_and_session_writes() {
        let mut history = unwritable_store();
        let source = PlaylistItem::Url("https://example.test/watch".to_owned());
        history.record_source_opened(&source, None, false, HistoryTitleUpdate::Preserve);

        history
            .remove_source_persisted(&source, true)
            .expect_err("save must fail on an unwritable path");

        assert_eq!(history.search("").len(), 1);
        assert!(!history.is_source_suppressed(&source));
        history.record_source_with_title(
            &source,
            30.0,
            300.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        assert_eq!(history.resume_position_for_source(&source), Some(30.0));
    }

    #[test]
    fn active_removal_blocks_every_late_write_until_explicit_reopen() {
        let root = unique_temp_dir("okp-session-history-active-removal");
        let history_path = root.path().join("history.json");
        let source = PlaylistItem::Url("https://example.test/live/channel".to_owned());
        let mut history = HistoryStore::open_path(history_path.clone());
        history.record_source_opened(&source, None, false, HistoryTitleUpdate::Preserve);
        history.save().expect("seed persisted history");

        assert!(
            history
                .remove_source_persisted(&source, true)
                .expect("persist active removal")
        );
        assert!(history.is_source_suppressed(&source));

        // These are the periodic unknown-duration open, progress/preferences, and EOF paths.
        history.record_source_opened(&source, None, false, HistoryTitleUpdate::Preserve);
        history.record_source_with_title(
            &source,
            30.0,
            300.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.record_source_preferences(
            &source,
            Preferences {
                speed: Some(1.25),
                ..Preferences::default()
            },
            false,
        );
        assert_eq!(history.mark_source_finished(&source, false), None);
        history.save().expect("exit save after removal");
        assert!(history.search("").is_empty());
        assert!(
            HistoryStore::open_path(history_path.clone())
                .search("")
                .is_empty()
        );

        history.begin_source_open(&source, HistoryOpenIntent::Automatic);
        history.record_source_opened(&source, None, false, HistoryTitleUpdate::Preserve);
        assert!(history.search("").is_empty());

        history.begin_source_open(&source, HistoryOpenIntent::Explicit);
        history.record_source_opened(&source, None, false, HistoryTitleUpdate::Preserve);
        history.save().expect("persist explicit reopen");
        assert_eq!(HistoryStore::open_path(history_path).search("").len(), 1);
    }

    #[test]
    fn an_interrupted_write_leaves_the_previous_file_intact() {
        let root = unique_temp_dir("okp-session-history-interrupted");
        let path = root.path().join("history.json");
        let mut history = HistoryStore::open_path(path.clone());
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.save().expect("the first save succeeds");
        let previous = fs::read(&path).expect("the first save wrote the file");

        // The process stops half way through writing the new document.
        record(&mut history, "/media/other.mkv", 200.0, 900.0, false);
        let json = serde_json::to_vec_pretty(&history.data).expect("history serialises");
        let error = write_atomically(&path, &json, |file, bytes| {
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(io::Error::new(io::ErrorKind::Interrupted, "power cut"))
        })
        .expect_err("the interrupted write fails");

        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            fs::read(&path).expect("the file is still there"),
            previous,
            "the previous history must survive byte for byte"
        );
        assert!(
            !path.with_extension("json.tmp").exists(),
            "the half-written temporary file is cleaned up"
        );
        let reopened = HistoryStore::open_path(path);
        assert!(!reopened.read_failed());
        assert_eq!(
            reopened.resume_position_for_source(&local("/media/movie.mkv")),
            Some(120.0)
        );
    }

    #[test]
    fn a_temporary_file_left_by_a_crash_is_ignored_and_replaced() {
        let root = unique_temp_dir("okp-session-history-stale-temporary");
        let path = root.path().join("history.json");
        let mut history = HistoryStore::open_path(path.clone());
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.save().expect("the first save succeeds");
        fs::write(path.with_extension("json.tmp"), b"{\"version\":2,\"fi")
            .expect("a crash left half a document behind");

        let mut reopened = HistoryStore::open_path(path.clone());
        assert!(!reopened.read_failed());
        record(&mut reopened, "/media/movie.mkv", 150.0, 600.0, false);
        reopened.save().expect("saving over the leftover succeeds");

        assert_eq!(
            HistoryStore::open_path(path).resume_position_for_source(&local("/media/movie.mkv")),
            Some(150.0)
        );
    }

    #[test]
    fn an_unreadable_file_opens_empty_and_reports_it() {
        let root = unique_temp_dir("okp-session-history-corrupt");
        let path = root.path().join("history.json");
        fs::write(&path, b"not json").expect("corrupt fixture");

        let history = HistoryStore::open_path(path);
        assert!(history.read_failed());
        assert!(history.search("").is_empty());
    }

    #[test]
    fn saving_over_an_unreadable_file_moves_it_aside_first() {
        let root = unique_temp_dir("okp-session-history-keep-unreadable");
        let path = root.path().join("history.json");
        let original = b"{\"version\":2,\"files\":{\"/media/keep.mkv\":{\"posi".to_vec();
        fs::write(&path, &original).expect("corrupt fixture");

        let mut history = HistoryStore::open_path(path.clone());
        assert!(history.read_failed());
        assert_eq!(
            history.unreadable_copy(),
            None,
            "nothing moves before a save"
        );
        record(&mut history, "/media/movie.mkv", 120.0, 600.0, false);
        history.save().expect("the save succeeds");

        let kept = history
            .unreadable_copy()
            .expect("the unreadable file was kept")
            .to_path_buf();
        assert!(
            kept.file_name().is_some_and(|name| name
                .to_string_lossy()
                .starts_with("history.json.unreadable-")),
            "{kept:?}"
        );
        assert_eq!(fs::read(&kept).expect("the kept file"), original);
        assert!(history.read_failed(), "what the file held is still missing");
        assert_eq!(
            HistoryStore::open_path(path.clone())
                .resume_position_for_source(&local("/media/movie.mkv")),
            Some(120.0)
        );

        // Later saves write the new file only.
        record(&mut history, "/media/movie.mkv", 150.0, 600.0, false);
        history.save().expect("a second save");
        assert_eq!(fs::read(&kept).expect("the kept file"), original);
        assert_eq!(
            fs::read_dir(root.path()).expect("data directory").count(),
            2,
            "the new file and the kept one"
        );
    }

    #[test]
    fn a_kept_copy_never_replaces_an_earlier_one() {
        let root = unique_temp_dir("okp-session-history-keep-twice");
        let path = root.path().join("history.json");
        let earlier = root.path().join("history.json.unreadable-5");
        fs::write(&earlier, b"earlier").expect("an earlier kept file");
        fs::write(&path, b"later").expect("the unreadable file");

        let kept = keep_aside(&path, 5)
            .expect("the rename succeeds")
            .expect("the file was there");

        assert_eq!(kept, root.path().join("history.json.unreadable-5-1"));
        assert_eq!(fs::read(&earlier).expect("earlier"), b"earlier");
        assert_eq!(fs::read(&kept).expect("kept"), b"later");
        assert!(!path.exists());
        assert_eq!(
            keep_aside(&path, 5).expect("a missing file is nothing to keep"),
            None
        );
    }
}
