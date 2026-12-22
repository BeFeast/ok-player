//! The history documents: the `history` command, query and event groups.
//!
//! They follow the rules of [`crate::protocol`]: externally tagged `snake_case`
//! enums whose variants are all objects, `null` for absent optional values. The
//! golden fixtures in `fixtures/history/` pin every shape.

use okp_core::settings::HistoryRetention;
use okp_core::watch_activity::{HistoryCandidate, HistoryCategory};
use serde::{Deserialize, Serialize};

use crate::protocol::MediaSource;

/// `{"history":{"action":{...}}}` inside a command envelope. Resume, progress
/// and per-file memory need no command: the session does them as media opens,
/// plays and changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryAction {
    /// Turn the private session on or off. While it is on, nothing new is
    /// recorded, nothing remembered is applied to an open and past views
    /// stay out of every history query.
    SetPrivate {
        enabled: bool,
    },
    SetContinueHidden {
        source: MediaSource,
        hidden: bool,
    },
    SetHistoryHidden {
        source: MediaSource,
        hidden: bool,
    },
    SetCategory {
        source: MediaSource,
        category: Option<HistoryCategory>,
    },
    /// Keyed by the profile-bound digest supplied by the authenticated library.
    SetRemoteHidden {
        id: String,
        updated_at_unix: i64,
        from_history: bool,
        hidden: bool,
    },
    /// Remove one entry. The media itself is untouched. Removing the media that
    /// is playing keeps it playing and stops recording it until it is opened
    /// again.
    Remove {
        source: MediaSource,
    },
    /// The missing media is now at `to`: its entry, with the saved position and
    /// bookmarks, moves there. `to` must be a local file that exists.
    Relocate {
        source: MediaSource,
        to: MediaSource,
    },
    /// Remove those of `sources`, the entries the user confirmed, whose files are
    /// still gone. An entry on a drive that is not connected stays. Nothing on disk
    /// is touched.
    RemoveMissing {
        sources: Vec<MediaSource>,
    },
    /// Clear every persisted history entry without deleting any media files.
    /// Suppresses incidental saves for currently playing media until an
    /// explicit reopen.
    Clear {},
    /// Persist the watch-history retention policy and prune entries strictly
    /// older than the chosen window.
    SetRetention {
        retention: HistoryRetention,
    },
    /// Commit a confirmed native Trash operation for a local file: removes the
    /// persisted history row, prunes the source from the playlist and unloads
    /// matching active playback. URL sources are rejected.
    CommitTrashed {
        source: MediaSource,
    },
    /// Reopen an entry from the History page or the Continue watching shelf. It
    /// opens like `open` and answers like it. A URL plays its saved replay when a
    /// valid one exists: only a History reopen plays from the replay cache, as on
    /// Linux; opening the same URL any other way streams it.
    Open {
        source: MediaSource,
        #[serde(default)]
        resume_from: Option<f64>,
    },
}

/// The answer to a history action, in `{"result":{"history":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryActionResult {
    /// Carried out.
    Done {},
    /// There was nothing to change.
    Unchanged {},
    /// The history file could not be written; nothing changed.
    Failed { message: String },
}

/// `{"history":{"query":{...}}}` inside a query envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryQuery {
    /// Exact paths already listed by the folder scanner. No availability probes.
    LibraryMarks { paths: Vec<String> },
    ContinueWatching {
        limit: u32,
        utc_offset_seconds: i32,
        #[serde(default)]
        remote: Vec<HistoryCandidate>,
    },
    Timeline {
        #[serde(default)]
        search: String,
        utc_offset_seconds: i32,
        limit: u32,
        category: Option<HistoryCategory>,
        #[serde(default)]
        remote: Vec<HistoryCandidate>,
        /// Only the local entries whose files were last found gone.
        #[serde(default)]
        missing: bool,
    },
    /// How many listed local files are gone, as last found. Has every one checked
    /// again in the background; `changed` follows if that changes the answer.
    Missing {},
    /// The newest entries for the welcome screen's Continue watching shelf.
    WelcomeShelf {
        limit: u32,
        /// The shell's current offset from UTC in seconds. `when` labels are
        /// local to it.
        utc_offset_seconds: i32,
    },
    /// Every entry for the History page, newest first and grouped by day,
    /// keeping those whose title, folder or location contains `search`
    /// (ignoring case; empty keeps all).
    Page {
        #[serde(default)]
        search: String,
        /// The shell's current offset from UTC in seconds. Days and `when`
        /// labels are local to it.
        utc_offset_seconds: i32,
    },
    /// A growing prefix of the History results, including unavailable media.
    /// The order is identical across limits (newest first, then history key).
    PageWindow {
        #[serde(default)]
        search: String,
        utc_offset_seconds: i32,
        limit: u32,
    },
    /// Current privacy and retention state for Settings and History controls.
    Privacy {},
}

/// One retention window choice offered to the shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRetentionOption {
    pub retention: HistoryRetention,
    pub days: i64,
    pub label: String,
}

impl HistoryRetentionOption {
    pub(crate) fn all() -> Vec<Self> {
        HistoryRetention::ALL
            .into_iter()
            .map(|retention| Self {
                retention,
                days: retention.days(),
                label: retention.label().to_owned(),
            })
            .collect()
    }
}

/// The answer to a history query, in `{"result":{"history":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryQueryResult {
    LibraryMarks {
        private_session: bool,
        marks: Vec<okp_core::local_catalog::LibraryMark>,
    },
    WelcomeShelf {
        private_session: bool,
        entries: Vec<HistoryEntry>,
    },
    Page {
        private_session: bool,
        /// The history file was there when the session started but could not
        /// be read, so the page lists only what was recorded since.
        read_failed: bool,
        /// Where that file was moved before the first save wrote a new one, or
        /// `null` while it is still in place. It is never overwritten.
        unreadable_copy: Option<String>,
        /// The line under the page title, e.g. "Everything you’ve opened · kept forever".
        summary: String,
        /// The line after the last entry. Empty while more matching rows remain.
        end_cap: String,
        /// Non-empty day groups, newest first.
        sections: Vec<HistorySection>,
    },
    Missing {
        count: u64,
    },
    Privacy {
        private_session: bool,
        retention: HistoryRetention,
        retention_options: Vec<HistoryRetentionOption>,
        cleared: bool,
        entry_count: u64,
    },
}

/// One day group of the History page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySection {
    pub bucket: HistoryBucket,
    /// The group header, e.g. "TODAY".
    pub header: String,
    pub entries: Vec<HistoryEntry>,
}

/// One remembered source, ready to render.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    /// What to open to play it again.
    pub source: MediaSource,
    pub title: String,
    /// The folder breadcrumb, or the location itself when it has no folder.
    pub location: String,
    /// Last position (seconds); 0 once finished.
    pub position: f64,
    /// Duration (seconds); 0 when unknown.
    pub duration: f64,
    /// Watched fraction, 0 to 1.
    pub progress: f64,
    pub state: HistoryState,
    /// "Finished", "23m left", "2m in · 4%" or "Duration unknown".
    pub state_label: String,
    /// When it was last opened: "Today 21:14", "Yest. 16:40", "Tue 21:48", "12 Jun".
    pub when_label: String,
    /// When it was last opened, in Unix seconds.
    pub updated_at_unix: i64,
    /// Where opening it starts (seconds), or `null` for the start.
    pub resume_from: Option<f64>,
    /// Omitted in older replies and for available media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    /// `true` when the unavailable file may only be on a drive that is not connected,
    /// also while the disk has not answered yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline: Option<bool>,
    /// `true` when a ready karaoke result is cached for the local file as it is now
    /// (same path, size and modification time); omitted otherwise. Derived from the
    /// karaoke cache, never stored in the history file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub karaoke: Option<bool>,
    /// Additional metadata on timeline and continue_watching queries only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<HistoryCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_from_continue: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_episode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryState {
    Finished,
    Progress,
    Barely,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryBucket {
    Today,
    Yesterday,
    EarlierThisWeek,
    Earlier,
}

/// A history event, in `{"history":{"event":{...}}}` inside an event batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryEvent {
    /// The media that just loaded started from its remembered position
    /// (seconds), as the resume rules allow.
    Resumed { position: f64 },
    /// What the history queries answer has changed; query again to refresh.
    Changed {},
    /// The private session was turned on or off.
    PrivateSession { enabled: bool },
    /// The history file could not be written. The change is kept and written
    /// with the next save; this is reported once until a save succeeds.
    SaveFailed { message: String },
}

impl From<okp_core::history_format::HistoryStateKind> for HistoryState {
    fn from(kind: okp_core::history_format::HistoryStateKind) -> Self {
        use okp_core::history_format::HistoryStateKind;
        match kind {
            HistoryStateKind::Finished => Self::Finished,
            HistoryStateKind::Progress => Self::Progress,
            HistoryStateKind::Barely => Self::Barely,
        }
    }
}

impl From<okp_core::history_format::HistoryBucket> for HistoryBucket {
    fn from(bucket: okp_core::history_format::HistoryBucket) -> Self {
        use okp_core::history_format::HistoryBucket as Core;
        match bucket {
            Core::Today => Self::Today,
            Core::Yesterday => Self::Yesterday,
            Core::EarlierThisWeek => Self::EarlierThisWeek,
            Core::Earlier => Self::Earlier,
        }
    }
}
