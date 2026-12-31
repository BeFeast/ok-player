//! Cross-platform persistence schema for the watch history (EPIC #134, B9).
//!
//! The companion to [`crate::settings`]: the shared, versioned document both shells
//! converge on for resume positions and per-file playback state. Schema and migration
//! only — path resolution and file IO stay behind a shell seam (XDG on Linux,
//! `%APPDATA%` on Windows). The presentation helpers (day buckets, "when" labels) live
//! separately in [`crate::history_format`]; this module is the on-disk model.
//!
//! The canonical form (`{ "version": 2, "files": { "<path>": { … } } }`, snake_case) is
//! a superset of both current dialects, so migration never drops a platform's state:
//!
//! - **Linux alpha dialect** — the GTK shell's `{ "version": 1, "files": {…} }`, a
//!   structural subset that upgrades in place.
//! - **Windows dialect** — `OkPlayer.Core`'s bare `Dictionary<string, FileRecord>`
//!   (no wrapper, PascalCase fields, ISO-8601 `LastOpenedUtc`). Each record is remapped;
//!   the timestamp is parsed to Unix seconds and the `SubtitleId`/`AudioId` sentinels
//!   fold into the enabled/track-id preference pair.
//!
//! See `docs/core-compatibility.md` for the full migration story and the field map.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::nfo_metadata::HistoryTitleUpdate;
use crate::playlist::PlaylistItem;
use crate::video_geometry::VideoGeometry;
use crate::watch_activity::{RemoteDismissals, ViewOptions};
use crate::youtube_access::{YoutubeVideo, is_video_title};

/// Version stamped into the canonical document. Bumped from the Linux alpha `1` to mark
/// the unified cross-platform schema; a loaded `1` document upgrades to this.
pub const HISTORY_VERSION: u32 = 2;

/// The canonical history document: a version stamp and a map from media path to record.
/// The map is a [`BTreeMap`] so paths serialize in a stable, sorted order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub version: u32,
    #[serde(default)]
    pub files: BTreeMap<String, FileEntry>,
    #[serde(default, skip_serializing_if = "RemoteDismissals::is_empty")]
    pub remote_dismissals: RemoteDismissals,
}

impl Default for History {
    fn default() -> Self {
        Self {
            version: HISTORY_VERSION,
            files: BTreeMap::new(),
            remote_dismissals: RemoteDismissals::default(),
        }
    }
}

/// Session-scoped policy for writes that would add or update watch-history data.
/// Explicit deletions remain available in a private session, matching the Windows
/// behavior: privacy prevents new traces without making existing records immutable.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HistoryWriteMode {
    #[default]
    Record,
    Private,
    /// The user removed this source while it was still the active playback session.
    /// Every incidental write stays suppressed until a later explicit reopen.
    RemovedFromHistory,
}

/// A command exposed for one History row.
///
/// Source classification is shared so shells never manufacture a filesystem path from a URL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryRowCommand {
    SaveVideo,
    RemoveFromHistory,
    MoveToTrash,
}

const LOCAL_HISTORY_COMMANDS: [HistoryRowCommand; 2] = [
    HistoryRowCommand::RemoveFromHistory,
    HistoryRowCommand::MoveToTrash,
];
const URL_HISTORY_COMMANDS: [HistoryRowCommand; 2] = [
    HistoryRowCommand::SaveVideo,
    HistoryRowCommand::RemoveFromHistory,
];

/// Commands that are valid for the original persisted source identity.
pub fn history_row_commands(source: &PlaylistItem) -> &'static [HistoryRowCommand] {
    match source {
        PlaylistItem::Local(_) => &LOCAL_HISTORY_COMMANDS,
        PlaylistItem::Url(_) => &URL_HISTORY_COMMANDS,
    }
}

/// Whether a successful Trash operation must unload the current source.
///
/// Only an exactly matching local identity can trigger an unload. A URL can therefore never be
/// confused with a filesystem path, even if its text resembles one.
pub fn trash_unloads_current_source(
    source: &PlaylistItem,
    current_source: Option<&PlaylistItem>,
) -> bool {
    matches!(source, PlaylistItem::Local(_)) && current_source == Some(source)
}

/// What caused a source to be handed to the player.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryOpenIntent {
    /// A user-facing open, retry, or playlist selection.
    Explicit,
    /// Repeat, auto-advance, or another lifecycle-driven load.
    Automatic,
    /// An ordinary queue moved on by itself to this entry. Unlike [`Self::Automatic`] this ends
    /// what a private session left on it, once it has loaded
    /// ([`HistoryRecordingSession::queue_reached`]).
    QueueAdvance,
}

/// Why nothing is written down for a source. Each reason holds on its own.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HistoryMarks {
    /// The viewer removed it from History while it played, or cleared History.
    pub removed: bool,
    /// It was open in a private session, which may be over.
    pub private: bool,
}

/// Session-only suppression for active sources removed from History, and for what was open in a
/// private session.
///
/// The guard is deliberately independent from `record_opened`: periodic saves use that method
/// for duration-unknown URLs, so treating every call as a reopen would immediately resurrect a
/// removed stream. [`HistoryOpenIntent::Explicit`] releases the matching identity. The mark of a
/// private session also goes when an ordinary queue comes to the source; a removed one stays out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryRecordingSession {
    removed_sources: BTreeSet<String>,
    private_sources: BTreeSet<String>,
}

impl HistoryRecordingSession {
    /// The viewer removed `source` from History.
    pub fn suppress(&mut self, source: &PlaylistItem) {
        self.removed_sources.insert(source.history_key());
    }

    /// `source` was removed from History while it waited for Play, and now the viewer plays it.
    pub fn played_after_removal(&mut self, source: &PlaylistItem) {
        self.removed_sources.remove(&source.history_key());
    }

    /// `source` is open in a private session, or in a queue of one.
    pub fn suppress_private(&mut self, source: &PlaylistItem) {
        self.private_sources.insert(source.history_key());
    }

    /// An ordinary queue came to `source` by itself, and it has loaded.
    pub fn queue_reached(&mut self, source: &PlaylistItem) {
        self.release_private(source);
    }

    /// Only the private session ended for this source. A viewer's removal still holds.
    pub fn release_private(&mut self, source: &PlaylistItem) {
        self.private_sources.remove(&source.history_key());
    }

    pub fn marks(&self, source: &PlaylistItem) -> HistoryMarks {
        let key = source.history_key();
        HistoryMarks {
            removed: self.removed_sources.contains(&key),
            private: self.private_sources.contains(&key),
        }
    }

    /// Put back the `marks` that `source` had before an open which was none of the viewer's.
    pub fn restore_marks(&mut self, source: &PlaylistItem, marks: HistoryMarks) {
        if marks.removed {
            self.suppress(source);
        }
        if marks.private {
            self.suppress_private(source);
        }
    }

    pub fn source_opened(&mut self, source: &PlaylistItem, intent: HistoryOpenIntent) {
        if intent == HistoryOpenIntent::Explicit {
            let key = source.history_key();
            self.removed_sources.remove(&key);
            self.private_sources.remove(&key);
        }
    }

    pub fn write_mode(&self, source: &PlaylistItem, private_session: bool) -> HistoryWriteMode {
        // A Direct Play locator is consumed by one decoder in this process.
        // It cannot be resumed from a saved document or used as a bookmark.
        if private_session
            || matches!(source, PlaylistItem::Url(url) if crate::jellyfin::is_direct_play(url))
        {
            HistoryWriteMode::Private
        } else if self.is_suppressed(source) {
            HistoryWriteMode::RemovedFromHistory
        } else {
            HistoryWriteMode::Record
        }
    }

    pub fn is_suppressed(&self, source: &PlaylistItem) -> bool {
        self.marks(source) != HistoryMarks::default()
    }
}

/// Outcome of a portable history mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryWriteResult {
    Changed,
    Unchanged,
    Suppressed,
}

/// Which bookmark write a [`bookmark_suppressed_notice`] is about.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BookmarkWrite {
    Add,
    Rename,
}

/// What a shell tells the user when a bookmark write came back
/// [`HistoryWriteResult::Suppressed`]. In a private session that is the reason. Outside one,
/// the only suppression is a source removed from History while it played
/// ([`HistoryWriteMode::RemovedFromHistory`]), and its writes resume only after the file is
/// opened again explicitly, so the notice says so rather than blaming a private session (#807).
pub fn bookmark_suppressed_notice(private_session: bool, write: BookmarkWrite) -> &'static str {
    match (private_session, write) {
        (true, BookmarkWrite::Add) => "Private session — bookmark not saved",
        (true, BookmarkWrite::Rename) => "Private session — bookmark not renamed",
        (false, BookmarkWrite::Add) => "Removed from history — reopen the file to save bookmarks",
        (false, BookmarkWrite::Rename) => {
            "Removed from history — reopen the file to rename bookmarks"
        }
    }
}

/// Progress fields captured from the engine event snapshot. The shell supplies
/// the clock and title projection; the shared core owns validation, completion,
/// merge, and private-session behavior.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryProgressUpdate {
    pub position: f64,
    pub duration: f64,
    pub finished: bool,
    pub updated_at_unix: i64,
    pub title: HistoryTitleUpdate,
}

/// Fields known when the engine confirms that a source opened successfully.
///
/// A live stream can have no finite duration for its entire lifetime. History still
/// records that successful open with the schema's existing zero-duration representation,
/// while [`crate::recents_shelf::is_resumable`] continues to reject it. Reopening an
/// existing item preserves its prior progress until a later playback sample replaces it,
/// so confirming a load never erases an eligible resume point before the shell can apply it.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryOpenUpdate {
    pub duration: Option<f64>,
    pub updated_at_unix: i64,
    pub title: HistoryTitleUpdate,
}

impl History {
    /// Only match unambiguous public pages. Keep the original history keys,
    /// timestamps, progress and dismissal state independent across aliases.
    pub fn missing_youtube_pages(&self) -> BTreeSet<String> {
        self.files
            .iter()
            .filter_map(|(key, entry)| {
                if entry.view.hidden_from_history
                    || entry.title.as_deref().is_some_and(is_video_title)
                {
                    return None;
                }
                Some(YoutubeVideo::from_page(key, None, None)?.page_url)
            })
            .collect()
    }

    /// Newest visible title per canonical video page, across share links.
    pub fn known_youtube_titles(&self) -> BTreeMap<String, String> {
        let mut known = BTreeMap::new();
        for (key, entry) in &self.files {
            if entry.view.hidden_from_history || !crate::youtube_open::is_youtube_url(key) {
                continue;
            }
            let Some(page) = YoutubeVideo::from_page(key, None, None) else {
                continue;
            };
            if let Some(title) = entry.title.as_deref().filter(|s| is_video_title(s)) {
                let current = known
                    .entry(page.page_url)
                    .or_insert((i64::MIN, String::new()));
                if current.0 <= entry.updated_at_unix {
                    *current = (entry.updated_at_unix, title.trim().to_owned());
                }
            }
        }
        known
            .into_iter()
            .map(|(url, (_, title))| (url, title))
            .collect()
    }

    /// Recover old decoder placeholders from the newest known name of the
    /// same video. Saved queue labels are a fallback only.
    pub fn recover_youtube_titles(&mut self, saved: &BTreeMap<String, String>) -> bool {
        let known = self.known_youtube_titles();
        if known.is_empty() && saved.is_empty() {
            return false;
        }
        let mut changed = false;
        for (key, entry) in &mut self.files {
            if entry.view.hidden_from_history
                || !crate::youtube_open::is_youtube_url(key)
                || entry.title.as_deref().is_some_and(is_video_title)
            {
                continue;
            }
            let Some(page) = YoutubeVideo::from_page(key, None, None) else {
                continue;
            };
            if let Some(title) = known.get(&page.page_url).map(String::as_str).or_else(|| {
                saved
                    .get(&page.page_url)
                    .map(String::as_str)
                    .filter(|s| is_video_title(s))
            }) {
                entry.title = Some(title.to_owned());
                changed = true;
            }
        }
        changed
    }

    /// Load a history document from raw JSON, migrating whichever on-disk dialect it is.
    /// Returns `None` for input that matches no known dialect so the shell can fall back
    /// to an empty history, exactly as both shells already treat a corrupt file.
    pub fn load(raw: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let object = value.as_object()?;
        // The Linux alpha / canonical form wraps the map in `{ version, files }`; the
        // Windows form is a bare path->record dictionary with neither key.
        let is_native = object.contains_key("version")
            && object
                .get("files")
                .is_some_and(serde_json::Value::is_object);

        if is_native {
            let mut history: History = serde_json::from_value(value).ok()?;
            if history.version == 0 || history.version > HISTORY_VERSION {
                return None;
            }
            history.version = HISTORY_VERSION;
            history.normalize_preferences();
            Some(history)
        } else {
            let windows: BTreeMap<String, WindowsFileRecord> =
                serde_json::from_value(value).ok()?;
            let files = windows
                .into_iter()
                .map(|(path, record)| (path, record.into_entry()))
                .collect();
            Some(History {
                version: HISTORY_VERSION,
                files,
                remote_dismissals: RemoteDismissals::default(),
            })
        }
    }

    /// Where reopening `key` should start, or `None` to start at zero.
    ///
    /// The rule is [`crate::recents_shelf::is_resumable`]: a file resumes only from
    /// strictly inside the window between [`crate::recents_shelf::opening_end`] and
    /// [`crate::recents_shelf::completion_start`], and never once it is finished.
    pub fn resume_position(&self, key: &str) -> Option<f64> {
        let entry = self.files.get(key)?;
        crate::recents_shelf::is_resumable(key, entry).then_some(entry.position)
    }

    fn normalize_preferences(&mut self) {
        for entry in self.files.values_mut() {
            if let Some(geometry) = entry.preferences.video_geometry.as_mut() {
                *geometry = geometry.normalized();
            }
        }
    }

    /// Record progress without disturbing bookmarks, chapters, poster state, or
    /// unrelated preferences already carried by the file entry.
    pub fn record_progress(
        &mut self,
        key: &str,
        update: HistoryProgressUpdate,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        if key.is_empty()
            || !update.duration.is_finite()
            || update.duration < 0.0
            || !update.position.is_finite()
        {
            return HistoryWriteResult::Unchanged;
        }

        let (stored_position, finished) = if update.duration == 0.0 {
            // Zero means the engine has not exposed a finite duration. Do not persist a
            // free-running live position that could later be mistaken for a seek target.
            (
                0.0,
                update.finished || self.files.get(key).is_some_and(|record| record.finished),
            )
        } else {
            let complete_at = crate::recents_shelf::completion_start(update.duration);
            let final_stretch = update.position >= complete_at;
            let position = if update.finished || final_stretch {
                0.0
            } else {
                update.position.clamp(0.0, update.duration)
            };
            let existing_finished = self.files.get(key).is_some_and(|record| record.finished);
            (
                position,
                update.finished || (existing_finished && final_stretch),
            )
        };

        let record = self.files.entry(key.to_owned()).or_default();
        // An unknown sample adds recency/title information, not evidence that an
        // already known resume point or duration has disappeared.
        if update.duration > 0.0 || !record.duration.is_finite() || record.duration <= 0.0 {
            if finished
                || record
                    .preview_from
                    .is_some_and(|p| p + 120.0 >= stored_position)
            {
                record.preview_from = None;
            }
            record.position = stored_position;
            record.duration = update.duration;
            record.finished = finished;
        } else if update.finished {
            record.position = 0.0;
            record.finished = true;
        }
        record.updated_at_unix = update.updated_at_unix;
        record.update_title(key, update.title);
        HistoryWriteResult::Changed
    }

    /// Record a successful source open even when the engine has no finite duration.
    /// Existing progress is retained until an observed playback sample supersedes it.
    pub fn record_opened(
        &mut self,
        key: &str,
        update: HistoryOpenUpdate,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        if key.is_empty() {
            return HistoryWriteResult::Unchanged;
        }

        let duration = update
            .duration
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .unwrap_or(0.0);
        let record = self.files.entry(key.to_owned()).or_default();
        if duration > 0.0 {
            record.duration = duration;
        }
        record.updated_at_unix = update.updated_at_unix;
        record.update_title(key, update.title);
        HistoryWriteResult::Changed
    }

    /// Mark an entry watched to the end and drop its resume position, so the next
    /// open starts at zero.
    ///
    /// Reaching the end of a file is a lifecycle fact, not a position sample. By the
    /// time a shell observes the engine's end-of-file event the source is already
    /// unloaded and reports no position or duration at all, so a finish that has to
    /// carry a position can only be dropped ([#766]). This takes none.
    ///
    /// An absent key is left absent: finishing must not conjure a history row for a
    /// file that never had one, because that would change which files are listed
    /// rather than only where playback starts.
    ///
    /// [#766]: https://github.com/BeFeast/ok-player/issues/766
    pub fn mark_finished(
        &mut self,
        key: &str,
        updated_at_unix: i64,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        let Some(record) = self.files.get_mut(key) else {
            return HistoryWriteResult::Unchanged;
        };
        // Deliberately not short-circuited when the flag and the position already hold
        // these values. Watching a file to the end is an event, and History is sorted
        // and labelled from `updated_at_unix`, so a replay that ends where the last one
        // did still has to move the row to the top and refresh its "Opened" label.
        record.finished = true;
        record.preview_from = None;
        record.position = 0.0;
        record.updated_at_unix = updated_at_unix;
        HistoryWriteResult::Changed
    }

    /// Merge per-file playback preferences through the same private-session gate
    /// as progress writes.
    pub fn record_preferences(
        &mut self,
        key: &str,
        preferences: Preferences,
        updated_at_unix: i64,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        if key.is_empty() || preferences.is_empty() {
            return HistoryWriteResult::Unchanged;
        }

        let record = self.files.entry(key.to_owned()).or_default();
        record.preferences.merge(preferences);
        record.updated_at_unix = updated_at_unix;
        HistoryWriteResult::Changed
    }

    /// Add a user bookmark through the same write gate. Deleting an existing mark
    /// remains an explicit management action and is intentionally not gated.
    pub fn add_bookmark(
        &mut self,
        key: &str,
        time: f64,
        updated_at_unix: i64,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        self.add_named_bookmark(key, time, None, updated_at_unix, mode)
    }

    /// Add a user bookmark, optionally with a custom label, through the history write gate.
    pub fn add_named_bookmark(
        &mut self,
        key: &str,
        time: f64,
        title: Option<&str>,
        updated_at_unix: i64,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        if key.is_empty() {
            return HistoryWriteResult::Unchanged;
        }

        let record = self.files.entry(key.to_owned()).or_default();
        if !crate::bookmarks::add(&mut record.bookmarks, time) {
            return HistoryWriteResult::Unchanged;
        }
        if let Some(title) = title.and_then(crate::bookmarks::normalize_title) {
            crate::bookmarks::set_label(
                &record.bookmarks,
                &mut record.bookmark_labels,
                time,
                &title,
            );
        }
        record.updated_at_unix = updated_at_unix;
        HistoryWriteResult::Changed
    }

    /// Rename an existing bookmark (or clear its custom label back to default when blank).
    /// Respects the history write gate so private sessions never mutate persisted labels.
    pub fn rename_bookmark(
        &mut self,
        key: &str,
        time: f64,
        title: &str,
        updated_at_unix: i64,
        mode: HistoryWriteMode,
    ) -> HistoryWriteResult {
        if mode != HistoryWriteMode::Record {
            return HistoryWriteResult::Suppressed;
        }
        if key.is_empty() {
            return HistoryWriteResult::Unchanged;
        }
        let Some(record) = self.files.get_mut(key) else {
            return HistoryWriteResult::Unchanged;
        };
        if !crate::bookmarks::set_label(&record.bookmarks, &mut record.bookmark_labels, time, title)
        {
            return HistoryWriteResult::Unchanged;
        }
        record.updated_at_unix = updated_at_unix;
        HistoryWriteResult::Changed
    }

    pub fn remove_bookmark(&mut self, key: &str, time: f64) -> bool {
        let Some(record) = self.files.get_mut(key) else {
            return false;
        };
        let removed = crate::bookmarks::remove(&mut record.bookmarks, time);
        if removed {
            crate::bookmarks::remove_label(&mut record.bookmark_labels, time);
        }
        removed
    }

    /// Sorted `(time, custom_title)` bookmark entries for `key`.
    pub fn named_bookmarks(&self, key: &str) -> Vec<(f64, Option<String>)> {
        let Some(record) = self.files.get(key) else {
            return Vec::new();
        };
        record
            .bookmarks
            .iter()
            .copied()
            .map(|time| {
                let title =
                    crate::bookmarks::label_for(&record.bookmark_labels, time).map(str::to_owned);
                (time, title)
            })
            .collect()
    }

    /// Remove one exact persisted source identity and all History-owned state attached to it.
    /// The source media and every other record are outside this operation.
    pub fn remove(&mut self, key: &str) -> bool {
        self.files.remove(key).is_some()
    }

    /// The media at `from` is now at `to`: move its record there. When `to` has a
    /// record of its own, the two become one that keeps the furthest progress and
    /// the bookmarks of both. False when `from` is not remembered.
    pub fn relocate(&mut self, from: &str, to: &str) -> bool {
        if from == to || to.is_empty() {
            return false;
        }
        let Some(mut record) = self.files.remove(from) else {
            return false;
        };
        if let Some(other) = self.files.remove(to) {
            if other.finished || (!record.finished && other.position > record.position) {
                record.position = other.position;
                record.duration = other.duration;
                record.finished = other.finished;
                record.preview_from = other.preview_from;
            }
            record.fill_from(other);
        }
        // Found on purpose, so it is listed whatever was hidden at the new place.
        record.view.hidden_from_history = false;
        self.files.insert(to.to_owned(), record);
        true
    }

    /// Remove every record and return how many were present.
    pub fn clear(&mut self) -> usize {
        let removed = self.files.len();
        self.files.clear();
        removed
    }

    /// Remove records strictly older than the retention cutoff. A non-positive
    /// window keeps everything, and records without a usable timestamp are kept.
    pub fn prune_older_than(&mut self, now_unix: i64, days: i64) -> usize {
        if days <= 0 {
            return 0;
        }
        let cutoff = now_unix.saturating_sub(days.saturating_mul(86_400));
        let before = self.files.len();
        self.files
            .retain(|_, record| record.updated_at_unix <= 0 || record.updated_at_unix >= cutoff);
        before - self.files.len() + self.remote_dismissals.prune(cutoff)
    }
}

/// One media file's record: resume progress, a last-opened stamp (Unix seconds), and
/// the platform-specific extras carried for the shared schema.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub position: f64,
    pub duration: f64,
    pub finished: bool,
    pub updated_at_unix: i64,
    /// A short demonstration keeps a second point without disturbing resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_from: Option<f64>,
    #[serde(default, skip_serializing_if = "ViewOptions::is_empty")]
    pub view: ViewOptions,
    /// Windows `Title` — the display title cached for the continue-watching shelf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Windows `PosterPath` — cached poster frame for the continue-watching shelf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_path: Option<String>,
    /// Windows `Bookmarks` — user bookmark timestamps (seconds).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<f64>,
    /// Optional user-assigned titles for bookmarks, matched by timestamp.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmark_labels: Vec<crate::bookmarks::BookmarkLabel>,
    /// Windows `UserChapters` — user-authored chapter marks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<ChapterMark>,
    #[serde(default, skip_serializing_if = "Preferences::is_empty")]
    pub preferences: Preferences,
}

impl FileEntry {
    /// Take from `other`, a second record of the same media, what this one lacks. What
    /// both have stays as it is here, except that every bookmark is kept.
    fn fill_from(&mut self, other: FileEntry) {
        self.updated_at_unix = self.updated_at_unix.max(other.updated_at_unix);
        if self.duration <= 0.0 {
            self.duration = other.duration;
        }
        for &time in &other.bookmarks {
            crate::bookmarks::add(&mut self.bookmarks, time);
            // A mark both have keeps its title here, or takes the other's if it has none.
            let nearest = self
                .bookmarks
                .iter()
                .copied()
                .min_by(|a, b| (a - time).abs().total_cmp(&(b - time).abs()));
            if let Some(mark) = nearest
                && crate::bookmarks::label_for(&self.bookmark_labels, mark).is_none()
                && let Some(label) = crate::bookmarks::label_for(&other.bookmark_labels, time)
            {
                crate::bookmarks::set_label(
                    &self.bookmarks,
                    &mut self.bookmark_labels,
                    mark,
                    label,
                );
            }
        }
        if self.chapters.is_empty() {
            self.chapters = other.chapters;
        }
        let mine = std::mem::replace(&mut self.preferences, other.preferences);
        self.preferences.merge(mine);
        self.title = self.title.take().or(other.title);
        self.poster_path = self.poster_path.take().or(other.poster_path);
        self.view.category = self.view.category.or(other.view.category);
        self.view.device = self.view.device.take().or(other.view.device);
        self.view.hidden_from_continue |= other.view.hidden_from_continue;
    }

    fn update_title(&mut self, key: &str, update: HistoryTitleUpdate) {
        match update {
            HistoryTitleUpdate::Preserve => {}
            HistoryTitleUpdate::Clear => self.title = None,
            HistoryTitleUpdate::Set(title) => {
                if !crate::youtube_open::is_youtube_url(key) || is_video_title(&title) {
                    self.title = Some(title);
                }
            }
        }
    }
}

/// A user-authored chapter mark (Windows `ChapterMark`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChapterMark {
    pub time: f64,
    pub title: String,
}

/// Per-file playback preferences remembered across sessions (the Linux alpha set). The
/// audio/subtitle enable flags pair with their track ids: an explicit `false` records
/// "keep it off", a `true` with a track id records the chosen track.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_track_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_track_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_subtitle_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_subtitle_track_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_delay: Option<f64>,
    /// The name of the subtitle that `subtitle_delay` is of. It goes along with that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_delay_of: Option<String>,
    /// The delay of each subtitle by its name: see [`crate::subtitle_delays`]. None in an entry of a
    /// player that knows only the one `subtitle_delay`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_delays: Option<std::collections::BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_scale: Option<f64>,
    /// Per-file audio delay in seconds, remembered like [`Self::subtitle_delay`]
    /// so a sync correction survives across sessions. Held independently of the
    /// subtitle delay: nudging one never disturbs the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_delay: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// Per-file output volume in percent, boost above 100 included (PRD §12.2).
    /// Written by the macOS session; the GTK shell keeps volume global for now and
    /// leaves a recorded value untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// Per-file aspect, zoom/pan, rotation, fill, and deinterlace choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_geometry: Option<VideoGeometry>,
    /// Play this online video in AV1 where the player would take H.264 (#797).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av1: Option<bool>,
}

impl Preferences {
    /// True when no preference is recorded — the record then omits the whole section.
    pub fn is_empty(&self) -> bool {
        self.audio_enabled.is_none()
            && self.audio_track_id.is_none()
            && self.subtitle_enabled.is_none()
            && self.subtitle_track_id.is_none()
            && self.secondary_subtitle_enabled.is_none()
            && self.secondary_subtitle_track_id.is_none()
            && self.subtitle_delay.is_none()
            && self.subtitle_delays.is_none()
            && self.subtitle_scale.is_none()
            && self.audio_delay.is_none()
            && self.speed.is_none()
            && self.volume.is_none()
            && self.video_geometry.is_none()
            && self.av1.is_none()
    }

    /// Overlay the set fields of `updated` onto `self`, leaving untouched fields intact.
    /// An enable flag and its track id move together so a track choice never desyncs
    /// from its on/off state.
    pub fn merge(&mut self, updated: Preferences) {
        if updated.audio_enabled.is_some() {
            self.audio_enabled = updated.audio_enabled;
            self.audio_track_id = updated.audio_track_id;
        }
        if updated.subtitle_enabled.is_some() {
            self.subtitle_enabled = updated.subtitle_enabled;
            self.subtitle_track_id = updated.subtitle_track_id;
        }
        if updated.secondary_subtitle_enabled.is_some() {
            self.secondary_subtitle_enabled = updated.secondary_subtitle_enabled;
            self.secondary_subtitle_track_id = updated.secondary_subtitle_track_id;
        }
        if updated.subtitle_delay.is_some() {
            self.subtitle_delay = updated.subtitle_delay;
            self.subtitle_delay_of = updated.subtitle_delay_of;
        }
        if updated.subtitle_delays.is_some() {
            self.subtitle_delays = updated.subtitle_delays;
        }
        if updated.subtitle_scale.is_some() {
            self.subtitle_scale = updated.subtitle_scale;
        }
        if updated.audio_delay.is_some() {
            self.audio_delay = updated.audio_delay;
        }
        if updated.speed.is_some() {
            self.speed = updated.speed;
        }
        if updated.volume.is_some() {
            self.volume = updated.volume;
        }
        if updated.video_geometry.is_some() {
            self.video_geometry = updated.video_geometry.map(VideoGeometry::normalized);
        }
        if updated.av1.is_some() {
            self.av1 = updated.av1;
        }
    }
}

/// Deserialization shape for one Windows `FileRecord`: PascalCase, with the optional
/// fields absent (not null) in older records. Converted to a canonical [`FileEntry`] by
/// [`WindowsFileRecord::into_entry`].
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct WindowsFileRecord {
    position: f64,
    duration: f64,
    finished: bool,
    last_opened_utc: String,
    title: Option<String>,
    poster_path: Option<String>,
    subtitle_id: Option<i64>,
    audio_id: Option<i64>,
    bookmarks: Vec<f64>,
    user_chapters: Vec<WindowsChapter>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct WindowsChapter {
    time: f64,
    title: String,
}

impl WindowsFileRecord {
    fn into_entry(self) -> FileEntry {
        let (audio_enabled, audio_track_id) = track_selection(self.audio_id);
        let (subtitle_enabled, subtitle_track_id) = track_selection(self.subtitle_id);
        FileEntry {
            preview_from: None,
            view: ViewOptions::default(),
            position: self.position,
            duration: self.duration,
            finished: self.finished,
            // An unparseable stamp falls back to the epoch; real Windows files always
            // carry `DateTime.UtcNow.ToString("o")`, which parses.
            updated_at_unix: parse_iso8601_utc_seconds(&self.last_opened_utc).unwrap_or(0),
            title: self.title,
            poster_path: self.poster_path,
            bookmarks: self.bookmarks,
            bookmark_labels: Vec::new(),
            chapters: self
                .user_chapters
                .into_iter()
                .map(|chapter| ChapterMark {
                    time: chapter.time,
                    title: chapter.title,
                })
                .collect(),
            preferences: Preferences {
                audio_enabled,
                audio_track_id,
                subtitle_enabled,
                subtitle_track_id,
                ..Preferences::default()
            },
        }
    }
}

/// Fold a Windows track-id sentinel into the canonical enable/track-id pair: `None`
/// (unrecorded) stays unset, a negative id (`-1` = explicitly off) records "disabled",
/// and any other id records "enabled" on that track.
fn track_selection(id: Option<i64>) -> (Option<bool>, Option<i64>) {
    match id {
        None => (None, None),
        Some(id) if id < 0 => (Some(false), None),
        Some(id) => (Some(true), Some(id)),
    }
}

/// Parse the whole-second UTC value of an ISO-8601 round-trip stamp
/// (`YYYY-MM-DDTHH:MM:SS[.fffffff]Z`, what `DateTime.UtcNow.ToString("o")` emits) into
/// Unix seconds. Fractional seconds and any zone suffix are ignored; only the `Z` UTC
/// form Windows writes is interpreted.
fn parse_iso8601_utc_seconds(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i32 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    // Trim fractional seconds and the trailing zone designator from the seconds field.
    let seconds: i64 = time_parts
        .next()?
        .split(['.', 'Z', '+', '-'])
        .next()?
        .parse()
        .ok()?;

    let days = crate::history_format::days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + seconds)
}

#[cfg(test)]
mod resume_journeys {
    //! Where a reopened file starts, driven end to end the way the shell drives it:
    //! periodic position samples during playback, then whichever transition ended it.
    use super::*;

    const KEY: &str = "/media/clip.mkv";

    fn sample(history: &mut History, position: f64, duration: f64) {
        history.record_progress(
            KEY,
            HistoryProgressUpdate {
                position,
                duration,
                finished: false,
                updated_at_unix: 1_700_000_000,
                title: HistoryTitleUpdate::Preserve,
            },
            HistoryWriteMode::Record,
        );
    }

    #[test]
    fn a_file_played_to_its_end_reopens_at_the_beginning() {
        // The operator's file: 19.07 s long, last periodic sample at 12.83 s, then the
        // engine hit end of file. 12.83 sits below the completion window, so nothing but
        // the end-of-file transition itself can stop it from resuming.
        let mut history = History::default();
        sample(&mut history, 12.83, 19.07);
        assert_eq!(history.resume_position(KEY), Some(12.83));

        history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        assert_eq!(history.resume_position(KEY), None);
        assert_eq!(history.files[KEY].position, 0.0);
        assert!(history.files[KEY].finished);
    }

    #[test]
    fn a_file_stopped_in_the_middle_reopens_where_it_stopped() {
        let mut history = History::default();
        sample(&mut history, 120.0, 600.0);

        assert_eq!(history.resume_position(KEY), Some(120.0));
    }

    #[test]
    fn a_file_stopped_just_before_the_end_reopens_at_the_beginning() {
        // Stopping inside the completion window counts as watched even without an
        // end-of-file event, on long media (the final 30 s) and short media (the final
        // 5%) alike.
        let mut long = History::default();
        sample(&mut long, 3_575.0, 3_600.0);
        assert_eq!(long.resume_position(KEY), None);

        let mut short = History::default();
        sample(&mut short, 18.2, 19.07);
        assert_eq!(short.resume_position(KEY), None);
    }

    #[test]
    fn the_completion_window_is_the_later_of_the_final_five_percent_and_the_final_thirty_seconds() {
        // A percentage alone would call six minutes of an unwatched two-hour film
        // finished; thirty seconds alone would call a nineteen-second clip finished the
        // moment it opened. Whichever lands later wins, so each length gets the rule
        // that fits it.
        let mut long = History::default();
        sample(&mut long, 3_400.0, 3_600.0);
        assert_eq!(long.resume_position(KEY), Some(3_400.0));

        let mut short = History::default();
        sample(&mut short, 2.0, 19.07);
        assert_eq!(short.resume_position(KEY), Some(2.0));
    }

    #[test]
    fn finishing_leaves_the_file_listed_in_history_with_everything_it_carried() {
        // Only where playback starts changes. A finished file is still a History row and
        // still owns its bookmarks, duration, and preferences.
        let mut history = History::default();
        sample(&mut history, 12.83, 19.07);
        history.add_bookmark(KEY, 5.0, 1_700_000_050, HistoryWriteMode::Record);
        let preferences = Preferences {
            audio_enabled: Some(true),
            audio_track_id: Some(2),
            ..Preferences::default()
        };
        history.record_preferences(
            KEY,
            preferences.clone(),
            1_700_000_060,
            HistoryWriteMode::Record,
        );

        history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        let listed = crate::recents_shelf::search(&history, "");
        assert!(listed.iter().any(|item| item.path == KEY));
        assert_eq!(history.files[KEY].bookmarks, vec![5.0]);
        assert_eq!(history.files[KEY].duration, 19.07);
        assert_eq!(history.files[KEY].preferences, preferences);
    }

    #[test]
    fn finishing_keeps_the_file_on_continue_watching_with_its_finished_state() {
        // The shelf selects by last-opened recency alone (#776): recently opened files
        // stay on it whether they were finished or stopped inside the completion
        // window. A finished row carries the Finished state — rendered instead of a
        // time-left chip — and refuses to resume, so it reopens from zero.
        let mut finished = History::default();
        sample(&mut finished, 12.83, 19.07);
        finished.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        let mut stopped_late = History::default();
        sample(&mut stopped_late, 18.6, 19.07);

        let crate::recents_shelf::WelcomeShelf::Items(items) =
            crate::recents_shelf::select(&finished, 10)
        else {
            panic!("expected the finished file on the shelf");
        };
        assert_eq!(items[0].path, KEY);
        assert_eq!(
            items[0].state_kind,
            crate::history_format::HistoryStateKind::Finished
        );
        assert_eq!(finished.resume_position(KEY), None);

        let crate::recents_shelf::WelcomeShelf::Items(items) =
            crate::recents_shelf::select(&stopped_late, 10)
        else {
            panic!("expected the late-stopped file on the shelf");
        };
        assert_eq!(items[0].path, KEY);
        assert_eq!(stopped_late.resume_position(KEY), None);
    }

    #[test]
    fn replaying_to_the_end_moves_the_file_back_to_the_top_of_history() {
        // History is ordered and labelled from the timestamp, so finishing a file that
        // was already finished still has to say when it happened.
        let mut history = History::default();
        sample(&mut history, 12.83, 19.07);
        history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        let result = history.mark_finished(KEY, 1_700_009_999, HistoryWriteMode::Record);

        assert_eq!(result, HistoryWriteResult::Changed);
        assert_eq!(history.files[KEY].updated_at_unix, 1_700_009_999);
    }

    #[test]
    fn finishing_never_creates_a_row_for_a_file_that_had_none() {
        // Clips shorter than the periodic sample interval reach the end without ever
        // having been written. Finishing must not start listing them.
        let mut history = History::default();

        let result = history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        assert_eq!(result, HistoryWriteResult::Unchanged);
        assert!(history.files.is_empty());
    }

    #[test]
    fn a_private_session_records_no_completion() {
        let mut history = History::default();
        sample(&mut history, 12.83, 19.07);

        let result = history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Private);

        assert_eq!(result, HistoryWriteResult::Suppressed);
        assert!(!history.files[KEY].finished);
    }

    #[test]
    fn replaying_a_finished_file_makes_it_resumable_again() {
        let mut history = History::default();
        sample(&mut history, 12.83, 19.07);
        history.mark_finished(KEY, 1_700_000_100, HistoryWriteMode::Record);

        sample(&mut history, 6.0, 19.07);

        assert_eq!(history.resume_position(KEY), Some(6.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_titles_survive_placeholder_opens_and_final_progress_samples() {
        let url = "https://youtu.be/fixture0001";
        let mut history = History::default();
        for title in [
            "Actual episode",
            " Untitled media ",
            "videoplayback?sig=discard",
        ] {
            history.record_opened(
                url,
                HistoryOpenUpdate {
                    duration: Some(80.0),
                    updated_at_unix: 1,
                    title: HistoryTitleUpdate::Set(title.to_owned()),
                },
                HistoryWriteMode::Record,
            );
            assert_eq!(history.files[url].title.as_deref(), Some("Actual episode"));
        }
        history.record_progress(
            url,
            HistoryProgressUpdate {
                position: 46.0,
                duration: 80.0,
                finished: false,
                updated_at_unix: 2,
                title: HistoryTitleUpdate::Set("Untitled media".to_owned()),
            },
            HistoryWriteMode::Record,
        );
        assert_eq!(history.files[url].title.as_deref(), Some("Actual episode"));
        assert_eq!(history.resume_position(url), Some(46.0));
    }

    #[test]
    fn bookmark_suppressed_notice_names_the_private_session_or_the_reopen_rule() {
        assert_eq!(
            bookmark_suppressed_notice(true, BookmarkWrite::Add),
            "Private session — bookmark not saved"
        );
        assert_eq!(
            bookmark_suppressed_notice(true, BookmarkWrite::Rename),
            "Private session — bookmark not renamed"
        );
        for write in [BookmarkWrite::Add, BookmarkWrite::Rename] {
            let notice = bookmark_suppressed_notice(false, write);
            assert!(
                notice.starts_with("Removed from history — reopen the file"),
                "{notice}"
            );
            assert!(!notice.contains("Private"), "{notice}");
        }
    }

    #[test]
    fn default_is_an_empty_current_version_document() {
        let history = History::default();
        assert_eq!(history.version, HISTORY_VERSION);
        assert!(history.files.is_empty());
    }

    #[test]
    fn load_rejects_unrecognized_input() {
        assert!(History::load("not json").is_none());
        assert!(History::load("[]").is_none());
        assert!(History::load("42").is_none());
    }

    #[test]
    fn load_rejects_a_future_version() {
        assert!(History::load(r#"{ "version": 99, "files": {} }"#).is_none());
    }

    // ---- Linux alpha (snake_case) dialect ----

    #[test]
    fn migrates_linux_alpha_document_in_place() {
        let raw = r#"{
            "version": 1,
            "files": {
                "/media/movie.mkv": {
                    "position": 120.0,
                    "duration": 600.0,
                    "finished": false,
                    "updated_at_unix": 1700000000,
                    "preferences": {
                        "subtitle_enabled": true,
                        "subtitle_track_id": 3,
                        "subtitle_delay": 0.25,
                        "speed": 1.25
                    }
                }
            }
        }"#;

        let history = History::load(raw).expect("linux alpha document should load");

        assert_eq!(history.version, HISTORY_VERSION);
        let entry = history.files.get("/media/movie.mkv").expect("entry");
        assert_eq!(entry.position, 120.0);
        assert_eq!(entry.duration, 600.0);
        assert!(!entry.finished);
        assert_eq!(entry.updated_at_unix, 1_700_000_000);
        assert_eq!(entry.preferences.subtitle_enabled, Some(true));
        assert_eq!(entry.preferences.subtitle_track_id, Some(3));
        assert_eq!(entry.preferences.subtitle_delay, Some(0.25));
        assert_eq!(entry.preferences.speed, Some(1.25));
        // Windows-only extras default to absent.
        assert_eq!(entry.title, None);
        assert!(entry.bookmarks.is_empty());
        assert!(entry.chapters.is_empty());
    }

    #[test]
    fn a_canonical_document_round_trips() {
        // Every field is named and none is at its default: a new field has to be added
        // here, and one that is not saved is found.
        let entry = FileEntry {
            position: 42.0,
            duration: 600.0,
            finished: true,
            updated_at_unix: 1_700_000_000,
            preview_from: Some(30.0),
            view: ViewOptions {
                category: Some(crate::watch_activity::HistoryCategory::Concert),
                hidden_from_continue: true,
                hidden_from_history: true,
                device: Some("Mac".to_owned()),
            },
            title: Some("Clip".to_owned()),
            poster_path: Some("/posters/clip.jpg".to_owned()),
            bookmarks: vec![7.0, 100.0],
            bookmark_labels: vec![crate::bookmarks::BookmarkLabel {
                time: 7.0,
                title: "Solo".to_owned(),
            }],
            chapters: vec![ChapterMark {
                time: 12.0,
                title: "Intro".to_owned(),
            }],
            preferences: Preferences {
                audio_enabled: Some(true),
                audio_track_id: Some(2),
                subtitle_enabled: Some(true),
                subtitle_track_id: Some(3),
                secondary_subtitle_enabled: Some(true),
                secondary_subtitle_track_id: Some(4),
                subtitle_delay: Some(0.25),
                subtitle_delay_of: Some("e:0:eng:0".to_owned()),
                subtitle_delays: Some([("e:0:eng:0".to_owned(), 0.25)].into()),
                subtitle_scale: Some(1.2),
                audio_delay: Some(-0.12),
                speed: Some(1.5),
                volume: Some(80.0),
                video_geometry: Some(VideoGeometry {
                    zoom: 1.5,
                    ..VideoGeometry::default()
                }),
                av1: None,
            },
        };
        let mut history = History::default();
        history.files.insert("/media/clip.mkv".to_owned(), entry);
        assert!(
            history
                .remote_dismissals
                .set_hidden(&"a".repeat(64), 1_700_000_000, true, true)
        );

        // The names on disk: users have files with them.
        let document = serde_json::json!({
            "version": 2,
            "files": { "/media/clip.mkv": {
                "position": 42.0, "duration": 600.0, "finished": true,
                "updated_at_unix": 1_700_000_000, "preview_from": 30.0,
                "view": {
                    "category": "concert", "hidden_from_continue": true,
                    "hidden_from_history": true, "device": "Mac"
                },
                "title": "Clip", "poster_path": "/posters/clip.jpg",
                "bookmarks": [7.0, 100.0],
                "bookmark_labels": [{ "time": 7.0, "title": "Solo" }],
                "chapters": [{ "time": 12.0, "title": "Intro" }],
                "preferences": {
                    "audio_enabled": true, "audio_track_id": 2,
                    "subtitle_enabled": true, "subtitle_track_id": 3,
                    "secondary_subtitle_enabled": true, "secondary_subtitle_track_id": 4,
                    "subtitle_delay": 0.25, "subtitle_delay_of": "e:0:eng:0",
                    "subtitle_delays": {"e:0:eng:0": 0.25}, "subtitle_scale": 1.2, "audio_delay": -0.12,
                    "speed": 1.5, "volume": 80.0,
                    "video_geometry": {
                        "aspect": "auto", "zoom": 1.5, "pan_x": 0.0, "pan_y": 0.0,
                        "rotation_degrees": 0, "fill_screen": false, "deinterlace": false
                    }
                }
            } },
            "remote_dismissals": { "history": { "a".repeat(64): 1_700_000_000 }, "shelf": {} }
        });
        assert_eq!(serde_json::to_value(&history).expect("serialize"), document);
        assert_eq!(History::load(&document.to_string()), Some(history));
    }

    #[test]
    fn a_linux_shaped_entry_omits_empty_windows_extras() {
        let mut history = History::default();
        history.files.insert(
            "/media/clip.mkv".to_owned(),
            FileEntry {
                position: 42.0,
                duration: 600.0,
                finished: false,
                updated_at_unix: 1_700_000_000,
                ..FileEntry::default()
            },
        );
        let json = serde_json::to_string(&history).expect("serialize");
        assert!(!json.contains("title"));
        assert!(!json.contains("poster_path"));
        assert!(!json.contains("bookmarks"));
        assert!(!json.contains("chapters"));
        assert!(!json.contains("preferences"));
    }

    // ---- Windows (PascalCase, bare dictionary) dialect ----

    #[test]
    fn migrates_windows_bare_dictionary() {
        // A representative Windows history.json: no wrapper, PascalCase, ISO-8601 stamp.
        let raw = r#"{
            "C:\\media\\movie.mkv": {
                "Position": 42.0,
                "Duration": 600.0,
                "Finished": false,
                "LastOpenedUtc": "2021-11-14T22:13:20.0000000Z",
                "Title": "movie",
                "PosterPath": "C:\\posters\\abcd.png",
                "SubtitleId": 3,
                "AudioId": 2,
                "Bookmarks": [7.0, 100.0],
                "UserChapters": [ { "Time": 12.0, "Title": "Intro" } ]
            }
        }"#;

        let history = History::load(raw).expect("windows document should load");

        assert_eq!(history.version, HISTORY_VERSION);
        let entry = history.files.get(r"C:\media\movie.mkv").expect("entry");
        assert_eq!(entry.position, 42.0);
        assert_eq!(entry.duration, 600.0);
        assert!(!entry.finished);
        // 2021-11-14T22:13:20Z == 1_636_928_000 Unix seconds.
        assert_eq!(entry.updated_at_unix, 1_636_928_000);
        assert_eq!(entry.title.as_deref(), Some("movie"));
        assert_eq!(entry.poster_path.as_deref(), Some(r"C:\posters\abcd.png"));
        assert_eq!(entry.bookmarks, vec![7.0, 100.0]);
        assert_eq!(entry.chapters.len(), 1);
        assert_eq!(entry.chapters[0].time, 12.0);
        assert_eq!(entry.chapters[0].title, "Intro");
        // Track ids fold into the enabled/track-id preference pair.
        assert_eq!(entry.preferences.subtitle_enabled, Some(true));
        assert_eq!(entry.preferences.subtitle_track_id, Some(3));
        assert_eq!(entry.preferences.audio_enabled, Some(true));
        assert_eq!(entry.preferences.audio_track_id, Some(2));
    }

    #[test]
    fn windows_off_and_absent_track_ids_map_to_the_right_preference() {
        let raw = r#"{
            "C:\\a.mkv": {
                "Position": 1.0, "Duration": 2.0, "Finished": false,
                "LastOpenedUtc": "2021-11-14T22:13:20.0000000Z",
                "SubtitleId": -1
            }
        }"#;
        let history = History::load(raw).expect("load");
        let entry = history.files.get(r"C:\a.mkv").expect("entry");
        // -1 = explicitly off: disabled, no track.
        assert_eq!(entry.preferences.subtitle_enabled, Some(false));
        assert_eq!(entry.preferences.subtitle_track_id, None);
        // Absent AudioId stays unrecorded.
        assert_eq!(entry.preferences.audio_enabled, None);
        assert_eq!(entry.preferences.audio_track_id, None);
    }

    #[test]
    fn migrates_a_minimal_windows_record_without_track_fields() {
        // Mirrors the C# HistoryServiceTests back-compat fixture.
        let raw = r#"{
            "C:\\media\\movie.mkv": {
                "Position": 42.0,
                "Duration": 600.0,
                "Finished": false,
                "LastOpenedUtc": "2021-11-14T22:13:20.0000000Z"
            }
        }"#;
        let history = History::load(raw).expect("load");
        let entry = history.files.get(r"C:\media\movie.mkv").expect("entry");
        assert!(entry.preferences.is_empty());
        assert!(entry.title.is_none());
    }

    #[test]
    fn empty_object_is_an_empty_windows_history() {
        let history = History::load("{}").expect("empty dictionary loads");
        assert_eq!(history.version, HISTORY_VERSION);
        assert!(history.files.is_empty());
    }

    // ---- helpers ----

    #[test]
    fn iso8601_epoch_and_a_known_stamp_parse() {
        assert_eq!(
            parse_iso8601_utc_seconds("1970-01-01T00:00:00.0000000Z"),
            Some(0)
        );
        assert_eq!(
            parse_iso8601_utc_seconds("2021-11-14T22:13:20.0000000Z"),
            Some(1_636_928_000)
        );
        // Fractional seconds are dropped; the whole second is kept.
        assert_eq!(
            parse_iso8601_utc_seconds("2021-11-14T22:13:20.9999999Z"),
            Some(1_636_928_000)
        );
        assert_eq!(parse_iso8601_utc_seconds("not a date"), None);
    }

    #[test]
    fn the_av1_choice_of_a_video_is_remembered_and_taken_back() {
        let mut kept = Preferences {
            audio_delay: Some(0.2),
            ..Preferences::default()
        };
        kept.merge(Preferences {
            av1: Some(true),
            ..Preferences::default()
        });
        let text = serde_json::to_string(&kept).unwrap();
        assert_eq!(text, r#"{"audio_delay":0.2,"av1":true}"#);
        let mut read: Preferences = serde_json::from_str(&text).unwrap();
        read.merge(Preferences::default());
        assert_eq!(read.av1, Some(true), "another choice leaves it");
        read.merge(Preferences {
            av1: Some(false),
            ..Preferences::default()
        });
        assert_eq!((read.av1, read.audio_delay), (Some(false), Some(0.2)));
    }

    #[test]
    fn preferences_merge_moves_a_track_id_with_its_flag() {
        let mut base = Preferences {
            audio_enabled: Some(true),
            audio_track_id: Some(1),
            subtitle_enabled: Some(true),
            subtitle_track_id: Some(3),
            speed: Some(0.75),
            ..Preferences::default()
        };
        // Subtitles were turned off: the old track must not come back with them.
        base.merge(Preferences {
            subtitle_enabled: Some(false),
            subtitle_scale: Some(1.2),
            ..Preferences::default()
        });

        assert_eq!(base.audio_enabled, Some(true));
        assert_eq!(base.audio_track_id, Some(1));
        assert_eq!(base.subtitle_enabled, Some(false));
        assert_eq!(base.subtitle_track_id, None);
        assert_eq!(base.subtitle_scale, Some(1.2));
        assert_eq!(base.speed, Some(0.75));

        base.merge(Preferences {
            audio_enabled: Some(false),
            secondary_subtitle_enabled: Some(true),
            secondary_subtitle_track_id: Some(4),
            ..Preferences::default()
        });
        assert_eq!(
            (base.audio_enabled, base.audio_track_id),
            (Some(false), None)
        );
        assert_eq!(base.secondary_subtitle_enabled, Some(true));
        assert_eq!(base.secondary_subtitle_track_id, Some(4));

        base.merge(Preferences {
            secondary_subtitle_enabled: Some(false),
            ..Preferences::default()
        });
        assert_eq!(base.secondary_subtitle_enabled, Some(false));
        assert_eq!(base.secondary_subtitle_track_id, None);
    }

    #[test]
    fn a_per_file_volume_round_trips_and_survives_merges_that_do_not_set_it() {
        let raw = r#"{
            "version": 2,
            "files": {
                "/media/movie.mkv": {
                    "position": 120.0,
                    "duration": 600.0,
                    "finished": false,
                    "updated_at_unix": 1700000000,
                    "preferences": { "volume": 135.0, "speed": 1.25 }
                }
            }
        }"#;
        let mut history = History::load(raw).expect("a document with a volume loads");
        let key = "/media/movie.mkv";
        assert_eq!(history.files[key].preferences.volume, Some(135.0));

        // A new volume replaces the recorded one.
        history.record_preferences(
            key,
            Preferences {
                volume: Some(80.0),
                ..Preferences::default()
            },
            1_700_000_050,
            HistoryWriteMode::Record,
        );
        assert_eq!(history.files[key].preferences.volume, Some(80.0));
        assert_eq!(history.files[key].preferences.speed, Some(1.25));

        // A shell that does not remember volume merges without it.
        history.record_preferences(
            key,
            Preferences {
                speed: Some(1.5),
                ..Preferences::default()
            },
            1_700_000_100,
            HistoryWriteMode::Record,
        );
        let saved = serde_json::to_string(&history).expect("history serialises");
        let reloaded = History::load(&saved).expect("the saved document loads");
        assert_eq!(reloaded.files[key].preferences.volume, Some(80.0));
        assert_eq!(reloaded.files[key].preferences.speed, Some(1.5));

        // Only a volume is still a recorded preference, and none is omitted.
        assert!(
            !Preferences {
                volume: Some(40.0),
                ..Preferences::default()
            }
            .is_empty()
        );
        assert!(
            !serde_json::to_string(&Preferences::default())
                .expect("preferences serialise")
                .contains("volume")
        );
    }

    #[test]
    fn video_geometry_round_trips_in_the_shared_preferences_schema() {
        let raw = r#"{
            "version": 2,
            "files": {
                "/media/movie.mkv": {
                    "position": 120.0,
                    "duration": 600.0,
                    "finished": false,
                    "updated_at_unix": 1700000000,
                    "preferences": {
                        "video_geometry": {
                            "aspect": "2.35:1",
                            "zoom": 1.5,
                            "pan_x": -0.2,
                            "pan_y": 0.1,
                            "rotation_degrees": 90,
                            "fill_screen": true,
                            "deinterlace": true
                        }
                    }
                }
            }
        }"#;

        let history = History::load(raw).expect("geometry document should load");
        let geometry = history.files["/media/movie.mkv"]
            .preferences
            .video_geometry
            .expect("geometry");
        assert_eq!(geometry.aspect, crate::video_geometry::VideoAspect::Cinema);
        assert_eq!(geometry.zoom, 1.5);
        assert_eq!(geometry.pan_x, -0.2);
        assert_eq!(geometry.pan_y, 0.1);
        assert_eq!(geometry.rotation_degrees, 90);
        assert!(geometry.fill_screen);
        assert!(geometry.deinterlace);

        let serialized = serde_json::to_string(&history).expect("serialize");
        assert!(serialized.contains("\"video_geometry\""));
        assert_eq!(History::load(&serialized), Some(history));
    }

    #[test]
    fn video_geometry_merge_replaces_only_geometry_and_normalizes_it() {
        let mut preferences = Preferences {
            subtitle_delay: Some(0.25),
            speed: Some(0.75),
            video_geometry: Some(VideoGeometry {
                zoom: 1.5,
                ..VideoGeometry::default()
            }),
            ..Preferences::default()
        };
        preferences.merge(Preferences {
            video_geometry: Some(VideoGeometry {
                zoom: 99.0,
                pan_x: 0.4,
                rotation_degrees: -90,
                ..VideoGeometry::default()
            }),
            ..Preferences::default()
        });

        assert_eq!(preferences.subtitle_delay, Some(0.25));
        assert_eq!(preferences.speed, Some(0.75));
        let geometry = preferences.video_geometry.expect("geometry");
        assert_eq!(geometry.zoom, crate::video_geometry::ZOOM_MAX);
        assert_eq!(geometry.pan_x, 0.4);
        assert_eq!(geometry.rotation_degrees, 270);
    }

    #[test]
    fn loaded_geometry_is_normalized_before_the_shell_can_apply_it() {
        let raw = r#"{
            "version": 2,
            "files": {
                "/media/movie.mkv": {
                    "position": 0.0,
                    "duration": 0.0,
                    "finished": false,
                    "updated_at_unix": 0,
                    "preferences": {
                        "video_geometry": {
                            "zoom": 0.25,
                            "pan_x": 8.0,
                            "pan_y": -8.0,
                            "rotation_degrees": 91
                        }
                    }
                }
            }
        }"#;

        let history = History::load(raw).expect("geometry document should load");
        let geometry = history.files["/media/movie.mkv"]
            .preferences
            .video_geometry
            .expect("geometry");
        assert_eq!(geometry.zoom, 1.0);
        assert_eq!(geometry.pan_x, 0.0);
        assert_eq!(geometry.pan_y, 0.0);
        assert_eq!(geometry.rotation_degrees, 90);
    }

    #[test]
    fn audio_delay_is_remembered_independently_of_subtitle_delay() {
        // A lone audio_delay counts as content, so the section is not dropped.
        let mut base = Preferences {
            audio_delay: Some(-0.12),
            ..Preferences::default()
        };
        assert!(!base.is_empty());

        // Merging a subtitle-delay change must leave the audio delay untouched,
        // and vice versa — the two sync corrections never bleed into each other.
        base.merge(Preferences {
            subtitle_delay: Some(0.25),
            ..Preferences::default()
        });
        assert_eq!(base.audio_delay, Some(-0.12));
        assert_eq!(base.subtitle_delay, Some(0.25));

        base.merge(Preferences {
            audio_delay: Some(0.4),
            ..Preferences::default()
        });
        assert_eq!(base.audio_delay, Some(0.4));
        assert_eq!(base.subtitle_delay, Some(0.25));
    }

    #[test]
    fn audio_delay_round_trips_through_json() {
        let raw = r#"{
            "version": 1,
            "files": {
                "/media/song.mka": {
                    "position": 0.0,
                    "duration": 200.0,
                    "finished": false,
                    "updated_at_unix": 1700000000,
                    "preferences": { "audio_delay": 0.05 }
                }
            }
        }"#;

        let history = History::load(raw).expect("document with audio_delay should load");
        let entry = history.files.get("/media/song.mka").expect("entry");
        assert_eq!(entry.preferences.audio_delay, Some(0.05));

        // The field survives a save/load round-trip and stays snake_case.
        let serialized = serde_json::to_string(&history).expect("history serializes");
        assert!(serialized.contains("\"audio_delay\":0.05"));
    }

    #[test]
    fn private_session_suppresses_every_new_history_write() {
        let mut history = History::default();
        history.files.insert(
            "/media/existing.mkv".to_owned(),
            FileEntry {
                position: 120.0,
                duration: 600.0,
                updated_at_unix: 1_700_000_000,
                ..FileEntry::default()
            },
        );
        let before = history.clone();

        assert_eq!(
            history.record_progress(
                "/media/private.mkv",
                HistoryProgressUpdate {
                    position: 90.0,
                    duration: 600.0,
                    finished: false,
                    updated_at_unix: 1_800_000_000,
                    title: HistoryTitleUpdate::Set("Private".to_owned()),
                },
                HistoryWriteMode::Private,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.record_preferences(
                "/media/existing.mkv",
                Preferences {
                    speed: Some(1.5),
                    ..Preferences::default()
                },
                1_800_000_000,
                HistoryWriteMode::Private,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.add_bookmark(
                "/media/existing.mkv",
                42.0,
                1_800_000_000,
                HistoryWriteMode::Private,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(history, before);
        assert_eq!(crate::recents_shelf::search(&history, "").len(), 1);
        assert_eq!(history.clear(), 1);
        assert!(history.files.is_empty());
    }

    #[test]
    fn retention_prunes_only_records_strictly_older_than_the_cutoff() {
        let now = 2_000_000_000;
        let cutoff = now - 30 * 86_400;
        let mut history = History::default();
        for (path, updated_at_unix) in [
            ("/media/stale.mkv", cutoff - 1),
            ("/media/cutoff.mkv", cutoff),
            ("/media/recent.mkv", now - 60),
            ("/media/unknown.mkv", 0),
        ] {
            history.files.insert(
                path.to_owned(),
                FileEntry {
                    updated_at_unix,
                    ..FileEntry::default()
                },
            );
        }

        assert_eq!(history.prune_older_than(now, 30), 1);
        assert!(!history.files.contains_key("/media/stale.mkv"));
        assert!(history.files.contains_key("/media/cutoff.mkv"));
        assert!(history.files.contains_key("/media/recent.mkv"));
        assert!(history.files.contains_key("/media/unknown.mkv"));
        assert_eq!(history.prune_older_than(now, 0), 0);
    }

    #[test]
    fn unknown_duration_progress_is_recorded_without_a_resume_target() {
        let key = "https://example.com/live/channel?quality=source";
        let mut history = History::default();

        assert_eq!(
            history.record_progress(
                key,
                HistoryProgressUpdate {
                    position: 173.0,
                    duration: 0.0,
                    finished: false,
                    updated_at_unix: 42,
                    title: HistoryTitleUpdate::Set("Live channel".to_owned()),
                },
                HistoryWriteMode::Record,
            ),
            HistoryWriteResult::Changed
        );

        let entry = history.files.get(key).expect("live URL history entry");
        assert_eq!(entry.position, 0.0);
        assert_eq!(entry.duration, 0.0);
        assert!(!entry.finished);
        assert_eq!(entry.title.as_deref(), Some("Live channel"));
        assert_eq!(history.resume_position(key), None);
    }

    #[test]
    fn successful_reopen_applies_known_duration_and_preserves_other_state() {
        let key = "https://example.com/watch?v=stable";
        for old_duration in [0.0, 600.0] {
            let mut history = History::default();
            history.files.insert(
                key.to_owned(),
                FileEntry {
                    duration: old_duration,
                    position: 120.0,
                    preferences: Preferences {
                        speed: Some(1.5),
                        ..Preferences::default()
                    },
                    ..FileEntry::default()
                },
            );
            let update = HistoryOpenUpdate {
                duration: Some(500.0),
                updated_at_unix: 20,
                title: HistoryTitleUpdate::Set("Resolved title".to_owned()),
            };
            let before = history.clone();
            assert_eq!(
                history.record_opened(key, update.clone(), HistoryWriteMode::Private),
                HistoryWriteResult::Suppressed
            );
            assert_eq!(history, before);
            assert_eq!(
                history.record_opened(key, update, HistoryWriteMode::Record),
                HistoryWriteResult::Changed
            );
            let record = &history.files[key];
            assert_eq!(record.duration, 500.0);
            assert_eq!(record.position, 120.0);
            assert_eq!(record.preferences, before.files[key].preferences);
            assert_eq!(record.updated_at_unix, 20);
            assert_eq!(record.title.as_deref(), Some("Resolved title"));
            assert_eq!(history.resume_position(key), Some(120.0));
        }
    }

    #[test]
    fn unknown_duration_sample_preserves_recorded_completion() {
        let key = "https://example.com/live";
        let mut history = History::default();
        let update = HistoryProgressUpdate {
            position: 75.0,
            duration: 0.0,
            finished: false,
            updated_at_unix: 10,
            title: HistoryTitleUpdate::Preserve,
        };
        history.record_progress(key, update.clone(), HistoryWriteMode::Record);
        history.mark_finished(key, 20, HistoryWriteMode::Record);
        history.record_progress(key, update, HistoryWriteMode::Record);
        assert!(history.files[key].finished);
        assert_eq!(history.files[key].duration, 0.0);
        assert_eq!(history.resume_position(key), None);
    }

    #[test]
    fn unknown_progress_preserves_known_resume_and_private_state() {
        let key = "https://example.com/watch?v=stable";
        let mut history = History::default();
        history.files.insert(
            key.to_owned(),
            FileEntry {
                position: 120.0,
                duration: 600.0,
                preferences: Preferences {
                    speed: Some(1.5),
                    ..Preferences::default()
                },
                ..FileEntry::default()
            },
        );
        let update = HistoryProgressUpdate {
            position: 0.0,
            duration: 0.0,
            finished: false,
            updated_at_unix: 20,
            title: HistoryTitleUpdate::Set("Refreshed title".to_owned()),
        };
        let before = history.clone();
        assert_eq!(
            history.record_progress(key, update.clone(), HistoryWriteMode::Private),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(history, before);
        assert_eq!(
            history.record_progress(key, update.clone(), HistoryWriteMode::Record),
            HistoryWriteResult::Changed
        );
        assert_eq!(history.files[key].duration, 600.0);
        assert_eq!(history.resume_position(key), Some(120.0));
        assert_eq!(
            history.files[key].preferences,
            before.files[key].preferences
        );
        assert_eq!(history.files[key].title.as_deref(), Some("Refreshed title"));
        assert_eq!(history.files[key].updated_at_unix, 20);

        // An explicit end event still clears resume without discarding known duration.
        history.record_progress(
            key,
            HistoryProgressUpdate {
                finished: true,
                ..update.clone()
            },
            HistoryWriteMode::Record,
        );
        assert_eq!(history.files[key].duration, 600.0);
        assert_eq!(history.files[key].position, 0.0);
        assert!(history.files[key].finished);
        history.record_progress(key, update, HistoryWriteMode::Record);
        assert!(history.files[key].finished);
        assert_eq!(history.resume_position(key), None);
    }

    #[test]
    fn successful_reopen_refreshes_identity_without_erasing_saved_progress() {
        let key = "https://example.com/watch?v=stable-id&list=queue";
        let mut history = History::default();
        history.record_progress(
            key,
            HistoryProgressUpdate {
                position: 120.0,
                duration: 600.0,
                finished: false,
                updated_at_unix: 10,
                title: HistoryTitleUpdate::Set("Original title".to_owned()),
            },
            HistoryWriteMode::Record,
        );

        assert_eq!(
            history.record_opened(
                key,
                HistoryOpenUpdate {
                    duration: None,
                    updated_at_unix: 20,
                    title: HistoryTitleUpdate::Set("Updated title".to_owned()),
                },
                HistoryWriteMode::Record,
            ),
            HistoryWriteResult::Changed
        );

        let entry = history.files.get(key).expect("reopened URL history entry");
        assert_eq!(entry.position, 120.0);
        assert_eq!(entry.duration, 600.0);
        assert_eq!(entry.updated_at_unix, 20);
        assert_eq!(entry.title.as_deref(), Some("Updated title"));
        assert_eq!(history.resume_position(key), Some(120.0));
    }

    #[test]
    fn history_commands_keep_urls_out_of_the_filesystem_lane() {
        let local = PlaylistItem::Local("/media/movie.mkv".into());
        let url = PlaylistItem::Url("https://cdn.example.test/tmp/movie.mkv".to_owned());

        assert_eq!(
            history_row_commands(&local),
            &[
                HistoryRowCommand::RemoveFromHistory,
                HistoryRowCommand::MoveToTrash
            ]
        );
        assert_eq!(
            history_row_commands(&url),
            &[
                HistoryRowCommand::SaveVideo,
                HistoryRowCommand::RemoveFromHistory
            ]
        );
        assert!(trash_unloads_current_source(&local, Some(&local)));
        assert!(!trash_unloads_current_source(&local, Some(&url)));
        assert!(!trash_unloads_current_source(&url, Some(&url)));
    }

    #[test]
    fn removing_one_identity_drops_only_its_history_owned_state() {
        let mut history = History::default();
        history.files.insert(
            "/media/remove.mkv".to_owned(),
            FileEntry {
                bookmarks: vec![12.0],
                chapters: vec![ChapterMark {
                    time: 20.0,
                    title: "Keep sidecar data outside History".to_owned(),
                }],
                ..FileEntry::default()
            },
        );
        history
            .files
            .insert("https://example.test/keep".to_owned(), FileEntry::default());

        assert!(history.remove("/media/remove.mkv"));
        assert!(!history.remove("/media/remove.mkv"));
        assert_eq!(
            history.files.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["https://example.test/keep"]
        );
    }

    #[test]
    fn removed_active_source_stays_suppressed_until_an_explicit_reopen() {
        let source = PlaylistItem::Url("https://example.test/live/channel".to_owned());
        let key = source.history_key();
        let mut history = History::default();
        history.files.insert(key.clone(), FileEntry::default());
        let mut session = HistoryRecordingSession::default();

        assert!(history.remove(&key));
        session.suppress(&source);
        assert_eq!(
            session.write_mode(&source, false),
            HistoryWriteMode::RemovedFromHistory
        );

        let mode = session.write_mode(&source, false);
        assert_eq!(
            history.record_opened(
                &key,
                HistoryOpenUpdate {
                    duration: None,
                    updated_at_unix: 10,
                    title: HistoryTitleUpdate::Preserve,
                },
                mode,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.record_progress(
                &key,
                HistoryProgressUpdate {
                    position: 30.0,
                    duration: 300.0,
                    finished: false,
                    updated_at_unix: 11,
                    title: HistoryTitleUpdate::Preserve,
                },
                mode,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.record_preferences(
                &key,
                Preferences {
                    speed: Some(1.25),
                    ..Preferences::default()
                },
                12,
                mode,
            ),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.mark_finished(&key, 13, mode),
            HistoryWriteResult::Suppressed
        );
        assert!(!history.files.contains_key(&key));

        session.source_opened(&source, HistoryOpenIntent::Automatic);
        assert!(session.is_suppressed(&source));
        assert_eq!(
            history.record_opened(
                &key,
                HistoryOpenUpdate {
                    duration: None,
                    updated_at_unix: 14,
                    title: HistoryTitleUpdate::Preserve,
                },
                session.write_mode(&source, false),
            ),
            HistoryWriteResult::Suppressed
        );

        session.source_opened(&source, HistoryOpenIntent::Explicit);
        assert!(!session.is_suppressed(&source));
        assert_eq!(
            history.record_opened(
                &key,
                HistoryOpenUpdate {
                    duration: None,
                    updated_at_unix: 15,
                    title: HistoryTitleUpdate::Preserve,
                },
                session.write_mode(&source, false),
            ),
            HistoryWriteResult::Changed
        );
        assert!(history.files.contains_key(&key));
    }

    #[test]
    fn a_queue_that_comes_to_a_source_ends_the_private_mark_and_never_a_removal() {
        let source = PlaylistItem::Local("/media/episode-3.mkv".into());
        for removed_first in [true, false] {
            let mut session = HistoryRecordingSession::default();
            session.suppress_private(&source);
            session.source_opened(&source, HistoryOpenIntent::QueueAdvance);
            assert!(session.marks(&source).private, "it has not loaded yet");
            session.queue_reached(&source);
            assert_eq!(session.write_mode(&source, false), HistoryWriteMode::Record);

            if removed_first {
                session.suppress(&source);
                session.suppress_private(&source);
            } else {
                session.suppress_private(&source);
                session.suppress(&source);
            }
            session.queue_reached(&source);
            let removed = HistoryMarks {
                removed: true,
                private: false,
            };
            assert_eq!(session.marks(&source), removed);
            assert_ne!(session.write_mode(&source, false), HistoryWriteMode::Record);

            session.source_opened(&source, HistoryOpenIntent::Explicit);
            assert!(!session.is_suppressed(&source));
            session.restore_marks(&source, removed);
            assert_eq!(session.marks(&source), removed);
        }
    }

    #[test]
    fn named_bookmarks_round_trip_rename_remove_and_private_gate() {
        let mut history = History::default();
        let key = "/media/chaptered.mkv";

        assert_eq!(
            history.add_named_bookmark(
                key,
                15.0,
                Some("  Key scene  "),
                100,
                HistoryWriteMode::Private
            ),
            HistoryWriteResult::Suppressed
        );
        assert!(history.named_bookmarks(key).is_empty());

        assert_eq!(
            history.add_named_bookmark(
                key,
                15.0,
                Some("  Key scene  "),
                101,
                HistoryWriteMode::Record
            ),
            HistoryWriteResult::Changed
        );
        assert_eq!(
            history.add_named_bookmark(key, 5.0, None, 102, HistoryWriteMode::Record),
            HistoryWriteResult::Changed
        );
        assert_eq!(
            history.named_bookmarks(key),
            vec![(5.0, None), (15.0, Some("Key scene".to_owned()))]
        );

        let json = serde_json::to_string(&history).expect("serialize");
        let reloaded = History::load(&json).expect("reload");
        assert_eq!(reloaded.named_bookmarks(key), history.named_bookmarks(key));

        assert_eq!(
            history.rename_bookmark(key, 15.0, "Private edit", 103, HistoryWriteMode::Private),
            HistoryWriteResult::Suppressed
        );
        assert_eq!(
            history.rename_bookmark(key, 15.0, "Climax", 104, HistoryWriteMode::Record),
            HistoryWriteResult::Changed
        );
        assert_eq!(
            history.named_bookmarks(key),
            vec![(5.0, None), (15.0, Some("Climax".to_owned()))]
        );

        assert!(history.remove_bookmark(key, 15.0));
        assert_eq!(history.named_bookmarks(key), vec![(5.0, None)]);
        assert!(history.files[key].bookmark_labels.is_empty());
    }

    /// A moved file keeps the furthest progress and every bookmark, also when it was
    /// already opened once from its new place.
    #[test]
    fn a_relocated_record_merges_with_the_one_at_its_new_place() {
        let mut history = History::default();
        let record = |position, updated_at_unix, bookmark, title: &str| FileEntry {
            position,
            duration: 100.0,
            updated_at_unix,
            bookmarks: vec![bookmark],
            bookmark_labels: vec![crate::bookmarks::BookmarkLabel {
                time: bookmark,
                title: title.to_owned(),
            }],
            ..FileEntry::default()
        };
        let mut old = record(57.0, 10, 5.0, "Old");
        old.bookmarks.push(80.0);
        old.preferences.speed = Some(1.5);
        let mut new = record(2.0, 20, 50.0, "New");
        new.bookmarks.push(80.0);
        new.bookmark_labels.push(crate::bookmarks::BookmarkLabel {
            time: 80.0,
            title: "Both".to_owned(),
        });
        new.title = Some("Film".to_owned());
        new.poster_path = Some("/poster.jpg".to_owned());
        new.view.category = Some(crate::watch_activity::HistoryCategory::Movie);
        new.view.hidden_from_history = true;
        new.preferences.speed = Some(1.0);
        new.preferences.volume = Some(40.0);
        history.files.insert("/old.mkv".to_owned(), old);
        history.files.insert("/new.mkv".to_owned(), new);

        assert!(!history.relocate("/unknown.mkv", "/new.mkv"));
        assert!(!history.relocate("/old.mkv", "/old.mkv"));
        assert!(history.relocate("/old.mkv", "/new.mkv"));
        assert_eq!(history.files.len(), 1);
        let merged = &history.files["/new.mkv"];
        assert_eq!((merged.position, merged.updated_at_unix), (57.0, 20));
        assert_eq!(
            history.named_bookmarks("/new.mkv"),
            vec![
                (5.0, Some("Old".to_owned())),
                (50.0, Some("New".to_owned())),
                (80.0, Some("Both".to_owned())),
            ]
        );
        assert_eq!(merged.title.as_deref(), Some("Film"));
        assert_eq!(merged.poster_path.as_deref(), Some("/poster.jpg"));
        assert_eq!(
            merged.view.category,
            Some(crate::watch_activity::HistoryCategory::Movie)
        );
        assert!(!merged.view.hidden_from_history, "a found file is listed");
        assert_eq!(merged.preferences.speed, Some(1.5));
        assert_eq!(merged.preferences.volume, Some(40.0));

        history.files.insert(
            "/end.mkv".to_owned(),
            FileEntry {
                finished: true,
                ..record(0.0, 5, 70.0, "End")
            },
        );
        assert!(history.relocate("/new.mkv", "/end.mkv"));
        assert!(history.files["/end.mkv"].finished, "finished is furthest");
    }
}
