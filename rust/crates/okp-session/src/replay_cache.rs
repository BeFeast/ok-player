//! Portable replay-cache coordinator and background downloader for [`crate::Session`]
//! and for a shell that plays through its own engine (Linux GTK, #993).
//!
//! All eligibility, capacity enforcement, pin accounting, privacy suppression and
//! safe `yt-dlp` process-group downloads live here and in [`okp_core::replay_cache`].
//! The behaviour is the Linux player's: every public HTTP(S) video the user opens is
//! saved through `yt-dlp`, and without `yt-dlp` nothing is saved and the status says
//! so. The size limit is a safety bound only.
//!
//! A session shell renders [`ReplayCacheView`] and dispatches [`ReplayCacheAction`].
//! A shell with its own engine keeps one [`SessionReplayCache`]: it offers each opened
//! URL ([`SessionReplayCache::offer_stream`]), polls it with what its engine plays
//! ([`SessionReplayCache::poll`]), shows [`SessionReplayCache::status_label`], and
//! asks it for a cached copy when History reopens a URL ([`SessionReplayCache::acquire`]).

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, MediaDownloadEvent, MediaDownloadOutcome,
    MediaDownloadRequest, is_public_http_url,
};
use okp_core::playlist::PlaylistItem;
use okp_core::replay_cache::{
    AcquiredReplay, MAX_REPLAY_CACHE_CAPACITY_BYTES, MIN_REPLAY_CACHE_CAPACITY_BYTES, ReplayCache,
    ReplayCacheLimitOption, ReplayCacheStaging, ReplayCacheStats, format_byte_size,
    replay_cache_limit_options, replay_source_key,
};
use serde::{Deserialize, Serialize};

use crate::media_download::{
    DownloadControl, Notify, PROBE_FAILED_PREFIX, REPLAY_LIMIT_MESSAGE, TOOL_UNAVAILABLE,
    push_event, run_yt_dlp_download,
};

/// Commands a shell sends to control replay caching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplayCacheAction {
    /// Turn replay caching on or off and persist the preference.
    SetEnabled { enabled: bool },
    /// Set the replay cache byte budget, persist it, and evict excess unpinned entries.
    SetLimit { max_bytes: u64 },
    /// Cancel an active background replay download, if one is running.
    CancelDownload {},
    /// Remove all unpinned owned replay files and abandoned partials.
    Clear {},
}

/// High-level replay-cache state projected to Settings → Integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCacheStatusKind {
    Idle,
    Disabled,
    Private,
    ToolUnavailable,
    Downloading,
    Ready,
    PlayingCached,
    Error,
}

/// Truthful replay-cache coverage state for the currently active source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCacheSourceState {
    None,
    PlayingCached,
    CachedReady,
    Caching,
    StreamingMiss,
    ExcludedPrivate,
    ExcludedDisabled,
    ExcludedIneligible,
}

impl ReplayCacheSourceState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "No online video active",
            Self::PlayingCached => "Playing from replay cache",
            Self::CachedReady => "Cached for instant replay",
            Self::Caching => "Caching in background",
            Self::StreamingMiss => "Streaming — not cached",
            Self::ExcludedPrivate => "Excluded — private session",
            Self::ExcludedDisabled => "Excluded — replay cache off",
            Self::ExcludedIneligible => "Excluded — live, playlist, or unsupported",
        }
    }
}

/// Portable Settings → Integration view of replay-cache state, coverage, and storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCacheView {
    pub enabled: bool,
    pub private_session: bool,
    pub status: ReplayCacheStatusKind,
    pub status_label: String,
    pub downloading: bool,
    pub download_percent: Option<u8>,
    pub can_cancel: bool,
    pub can_clear: bool,
    pub entry_count: u64,
    pub pinned_count: u64,
    pub used_bytes: u64,
    pub staged_bytes: u64,
    pub capacity_bytes: u64,
    pub usage_label: String,
    pub limit_options: Vec<ReplayCacheLimitOption>,
    pub active_source_state: ReplayCacheSourceState,
    pub active_source_label: String,
    pub last_notice: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum InternalStatus {
    Idle,
    Disabled,
    Private,
    ToolUnavailable,
    Downloading { percent: Option<u8> },
    Ready,
    Error(String),
}

impl InternalStatus {
    fn kind(&self) -> ReplayCacheStatusKind {
        match self {
            Self::Idle => ReplayCacheStatusKind::Idle,
            Self::Disabled => ReplayCacheStatusKind::Disabled,
            Self::Private => ReplayCacheStatusKind::Private,
            Self::ToolUnavailable => ReplayCacheStatusKind::ToolUnavailable,
            Self::Downloading { .. } => ReplayCacheStatusKind::Downloading,
            Self::Ready => ReplayCacheStatusKind::Ready,
            Self::Error(_) => ReplayCacheStatusKind::Error,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Idle => "Ready for eligible public videos".to_owned(),
            Self::Disabled => "Replay cache is off".to_owned(),
            Self::Private => "Paused for private session".to_owned(),
            Self::ToolUnavailable => "yt-dlp is not installed".to_owned(),
            Self::Downloading {
                percent: Some(percent),
            } => format!("Saving replay — {percent}%"),
            Self::Downloading { percent: None } => "Saving replay…".to_owned(),
            Self::Ready => "Replay ready for History".to_owned(),
            Self::Error(message) => message.clone(),
        }
    }

    fn percent(&self) -> Option<u8> {
        match self {
            Self::Downloading { percent } => *percent,
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct StreamCandidate {
    url: String,
    source_generation: u64,
    format_selector: Option<String>,
}

struct ActiveReplayDownload {
    job_id: DownloadJobId,
    url: String,
    staging: ReplayCacheStaging,
    control: Arc<DownloadControl>,
    worker: Option<JoinHandle<()>>,
    yielded: bool,
}

/// Replay cache runtime: policy, lazy storage, background `yt-dlp` downloads,
/// eviction, and view projection.
pub struct SessionReplayCache {
    root: Option<PathBuf>,
    enabled: bool,
    capacity_bytes: u64,
    private_session: bool,
    /// The `yt-dlp` that saves replays. Without it nothing is saved.
    yt_dlp: Option<PathBuf>,
    /// The `yt-dlp` options of the player's own JavaScript runtime, the same the
    /// playback resolver uses; empty when there is none.
    js_runtime: Vec<String>,
    cache: Option<ReplayCache>,
    cache_open_attempted: bool,
    candidate: Option<StreamCandidate>,
    active: Option<ActiveReplayDownload>,
    events: Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: Notify,
    staging_sequence: u64,
    next_job_id: u64,
    status: InternalStatus,
    ineligible_generation: Option<u64>,
    last_notice: Option<String>,
    /// The page URL and format selector of the replay handed out last, so a rejection
    /// reported by URL alone can name the selection the engine refused.
    acquired: Option<(String, Option<String>)>,
    /// Selections whose cached file the engine refused this session. Streaming still
    /// works for them; downloading the same selection again would only produce the same
    /// unusable file, so it is not armed until the selector changes or the app restarts.
    rejected: HashSet<(String, Option<String>)>,
}

/// What one [`SessionReplayCache::poll`] did.
pub struct PollOutcome {
    /// Status, progress or storage changed: a shown status needs refreshing.
    pub changed: bool,
    /// Notices to show the user, in order.
    pub notices: Vec<String>,
}

impl SessionReplayCache {
    /// A replay cache under `<cache_dir>/replay-cache`. `yt_dlp` is the executable that
    /// saves replays (see [`Self::set_yt_dlp`]); `notify` is called from download
    /// workers when an event is waiting for [`Self::poll`].
    pub fn new(
        cache_dir: Option<PathBuf>,
        enabled: bool,
        capacity_bytes: u64,
        yt_dlp: Option<PathBuf>,
        notify: Notify,
    ) -> Self {
        let capacity_bytes = capacity_bytes.clamp(
            MIN_REPLAY_CACHE_CAPACITY_BYTES,
            MAX_REPLAY_CACHE_CAPACITY_BYTES,
        );
        let mut cache = Self {
            root: cache_dir.map(|dir| dir.join("replay-cache")),
            enabled,
            capacity_bytes,
            private_session: false,
            yt_dlp,
            js_runtime: Vec::new(),
            cache: None,
            cache_open_attempted: false,
            candidate: None,
            active: None,
            events: Arc::new(Mutex::new(VecDeque::new())),
            notify,
            staging_sequence: unix_now_u64(),
            next_job_id: 1,
            status: InternalStatus::Idle,
            ineligible_generation: None,
            last_notice: None,
            acquired: None,
            rejected: HashSet::new(),
        };
        cache.status = cache.resting_status();
        cache
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }

    /// The status with nothing downloading: the policy that stops caching, a missing
    /// `yt-dlp`, or ready.
    fn resting_status(&self) -> InternalStatus {
        if self.private_session {
            InternalStatus::Private
        } else if !self.enabled {
            InternalStatus::Disabled
        } else if self.yt_dlp.is_none() {
            InternalStatus::ToolUnavailable
        } else {
            InternalStatus::Idle
        }
    }

    /// Set the `yt-dlp` that saves replays, or `None` when it is not installed. Returns
    /// true when the shown status changed.
    pub fn set_yt_dlp(&mut self, executable: Option<PathBuf>) -> bool {
        if self.yt_dlp == executable {
            return false;
        }
        self.yt_dlp = executable;
        if self.active.is_none()
            && matches!(
                self.status,
                InternalStatus::Idle | InternalStatus::ToolUnavailable
            )
        {
            let next = self.resting_status();
            if next != self.status {
                self.status = next;
                return true;
            }
        }
        false
    }

    /// Follow the playback resolver's tools: its `yt-dlp` ([`Self::set_yt_dlp`]) and
    /// the options of its JavaScript runtime, so a replay probes and downloads with
    /// the configuration that plays (#1239). Returns true when the shown status
    /// changed.
    pub fn set_tools(&mut self, executable: Option<PathBuf>, js_runtime: Vec<String>) -> bool {
        self.js_runtime = js_runtime;
        self.set_yt_dlp(executable)
    }

    /// The `yt-dlp` that saves replays, if one is installed.
    #[must_use]
    pub fn yt_dlp(&self) -> Option<&Path> {
        self.yt_dlp.as_deref()
    }

    /// Update the enabled flag. Turning off immediately cancels active downloads
    /// and disarms any pending candidate.
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        let changed = self.enabled != enabled;
        self.enabled = enabled;
        if enabled {
            // Re-applying "on" leaves a running download and its status alone.
            if changed && !self.private_session {
                self.status = self.resting_status();
            }
            self.last_notice = Some("Replay cache on".to_owned());
        } else {
            self.candidate = None;
            self.cancel_active();
            if !self.private_session {
                self.status = InternalStatus::Disabled;
            }
            self.last_notice = Some("Replay cache off".to_owned());
        }
        changed
    }

    /// Update the cache capacity and immediately evict oldest unpinned entries
    /// from existing on-disk storage when present.
    pub fn set_capacity(&mut self, max_bytes: u64) -> Result<usize, String> {
        if !(MIN_REPLAY_CACHE_CAPACITY_BYTES..=MAX_REPLAY_CACHE_CAPACITY_BYTES).contains(&max_bytes)
        {
            return Err("Replay cache limit must be between 1 byte and 50 GiB.".to_owned());
        }
        self.capacity_bytes = max_bytes;
        let evicted = if let Some(cache) = self.cache.as_ref() {
            cache
                .set_capacity(max_bytes)
                .map_err(|error| format!("Could not enforce replay cache limit: {error}"))?
        } else if !self.private_session
            && self.root.as_ref().is_some_and(|root| root.is_dir())
            && let Some(cache) = self.open_cache()
        {
            cache
                .set_capacity(max_bytes)
                .map_err(|error| format!("Could not enforce replay cache limit: {error}"))?
        } else {
            0
        };
        let label = format_byte_size(max_bytes);
        self.last_notice = Some(if evicted > 0 {
            format!(
                "Replay cache limit set to {label} (evicted {evicted} item{})",
                if evicted == 1 { "" } else { "s" }
            )
        } else {
            format!("Replay cache limit set to {label}")
        });
        Ok(evicted)
    }

    /// Pause or resume replay caching for Private Session. Never opens or writes
    /// to disk while Private Session is active.
    pub fn set_private(&mut self, private: bool) -> bool {
        if self.private_session == private {
            return false;
        }
        self.private_session = private;
        if private {
            self.candidate = None;
            self.cancel_active();
        }
        self.status = self.resting_status();
        true
    }

    #[must_use]
    pub fn is_private(&self) -> bool {
        self.private_session
    }

    /// Called when the active media source is replaced or closed.
    pub fn source_changed(&mut self) {
        self.candidate = None;
        self.ineligible_generation = None;
    }

    /// Arm a URL the user opened so `poll` can start a background download once
    /// playback proves a finite on-demand duration. `yt-dlp` decides what it can save:
    /// it rejects live streams and playlists before writing anything.
    pub fn offer_stream(
        &mut self,
        url: String,
        source_generation: u64,
        format_selector: Option<String>,
    ) {
        self.candidate = None;
        self.ineligible_generation = None;
        if self.private_session {
            self.status = InternalStatus::Private;
            return;
        }
        if !self.enabled {
            self.status = InternalStatus::Disabled;
            return;
        }
        if self.yt_dlp.is_none() {
            self.status = InternalStatus::ToolUnavailable;
            return;
        }
        if self.active.is_none() {
            self.status = InternalStatus::Idle;
        }
        if !is_public_http_url(&url) {
            self.ineligible_generation = Some(source_generation);
            return;
        }
        if self
            .rejected
            .contains(&(url.clone(), format_selector.clone()))
        {
            return;
        }
        self.candidate = Some(StreamCandidate {
            url,
            source_generation,
            format_selector,
        });
    }

    /// Attempt to acquire a valid, pinned local replay for `source_url`.
    /// Never opens or touches disk during Private Session or when the cache
    /// directory does not exist yet. A copy saved earlier stays usable while
    /// caching is off (Save video reuses it, as on Linux); a caller that only
    /// plays from the cache while it is on checks [`Self::is_enabled`].
    pub fn acquire(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        // Filed under the page's own address ([`replay_source_key`]); a copy
        // saved before that, under the exact URL opened, still counts.
        let key = replay_source_key(source_url);
        let replay = match self.acquire_exact(&key, format_selector) {
            Some(replay) => Some(replay),
            None if key != source_url => self.acquire_exact(source_url, format_selector),
            None => None,
        }?;
        self.acquired = Some((source_url.to_owned(), format_selector.map(str::to_owned)));
        Some(replay)
    }

    fn acquire_exact(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        if self.private_session {
            return None;
        }
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            return None;
        }
        let cache = self.open_cache()?;
        match cache.acquire_for_format(source_url, format_selector, unix_now_i64()) {
            Ok(replay) => replay,
            Err(error) => {
                eprintln!("Failed to read replay cache: {error}");
                self.status = InternalStatus::Error(
                    "Replay cache could not be read — streaming instead".to_owned(),
                );
                None
            }
        }
    }

    /// The saved copy an open of `source_url` plays: any open (History, Open URL, a
    /// browser handoff, an `ok-player://` link) of any URL shape of the same page, so a
    /// page watched before starts at once from disk. Never in a private session or while
    /// caching is off. A copy the engine then refuses goes to [`Self::invalidate`] and
    /// the URL streams.
    pub fn open_replay(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        if self.private_session || !self.enabled {
            return None;
        }
        self.acquire(source_url, format_selector)
    }

    /// Whether a saved copy of `url` would play instead of a fresh resolve.
    pub fn can_replay(&mut self, url: &str, format_selector: Option<&str>) -> bool {
        self.enabled
            && !self.private_session
            && self.open_cache().is_some()
            && self.has_cached_entry(url, format_selector)
    }

    /// Invalidate a cached entry that failed playback so fallback streams fresh, and stop
    /// re-caching the refused selection for the rest of the session.
    pub fn invalidate(&mut self, source_url: &str) {
        let selector = self
            .acquired
            .take()
            .filter(|(url, _)| url == source_url)
            .and_then(|(_, selector)| selector);
        self.rejected.insert((source_url.to_owned(), selector));
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            return;
        }
        let Some(cache) = self.open_cache() else {
            return;
        };
        let key = replay_source_key(source_url);
        for filed in [key.as_str(), source_url] {
            if let Err(error) = cache.invalidate(filed) {
                eprintln!("Failed to invalidate replay cache entry: {error}");
            }
        }
        self.last_notice = Some("Cached replay unavailable — streaming instead".to_owned());
    }

    /// Relinquish bandwidth without waiting for the worker on the session
    /// thread. A user's explicit cancel retains its normal notification.
    pub(crate) fn yield_to_playback(&mut self) {
        if let Some(active) = self.active.as_mut()
            && active.control.cancel()
        {
            active.yielded = true;
        }
    }

    /// Cancel an active background download, returning true if one was running.
    pub fn cancel_active(&mut self) -> bool {
        let Some(active) = self.active.as_ref() else {
            return false;
        };
        let cancelled = active.control.cancel();
        if cancelled {
            self.last_notice = Some("Canceling replay download…".to_owned());
        }
        cancelled
    }

    /// Remove all unpinned owned replay files and abandoned partials without
    /// touching pinned active files, a download in progress, or non-owned files.
    pub fn clear(&mut self) -> Result<String, String> {
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            let notice = "Replay cache was already empty".to_owned();
            self.last_notice = Some(notice.clone());
            return Ok(notice);
        }
        let Some(cache) = self.open_cache() else {
            return Err("Replay cache storage is unavailable.".to_owned());
        };
        let recovered = cache
            .recover_abandoned(cache_owner_alive)
            .map_err(|error| error.to_string())?;
        let cleared = cache.clear_unpinned().map_err(|error| error.to_string())?;
        let removed = cleared.removed + recovered;
        let pinned = cleared.retained_pinned;
        let notice = match (removed, pinned) {
            (0, 0) => "Replay cache was already empty".to_owned(),
            (removed, 0) => format!(
                "Cleared {removed} cached replay{}",
                if removed == 1 { "" } else { "s" }
            ),
            (removed, pinned) => format!(
                "Cleared {removed}; kept {pinned} active replay{}",
                if pinned == 1 { "" } else { "s" }
            ),
        };
        self.last_notice = Some(notice.clone());
        Ok(notice)
    }

    /// Drive candidate admission and drain background worker events. `current_url`
    /// is the URL the engine plays for `source_generation`; `is_live` is true when the
    /// source is already known to be live.
    pub fn poll(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        duration: Option<f64>,
        playing: bool,
        is_live: bool,
    ) -> PollOutcome {
        let before_status = self.status.clone();
        let before_active = self.active.is_some();
        let mut changed = false;

        if self.private_session || !self.enabled {
            self.candidate = None;
            self.cancel_active();
            self.status = if self.private_session {
                InternalStatus::Private
            } else {
                InternalStatus::Disabled
            };
        } else {
            if self.try_start(source_generation, current_url, duration, playing, is_live) {
                changed = true;
            }
        }

        let (drained_changed, notices) = self.drain_events(self.enabled && !self.private_session);
        changed |= drained_changed;

        // Policy remains authoritative after queued progress/terminal events.
        if self.private_session {
            self.status = InternalStatus::Private;
        } else if !self.enabled {
            self.status = InternalStatus::Disabled;
        }

        if self.status != before_status || self.active.is_some() != before_active {
            changed = true;
        }
        PollOutcome { changed, notices }
    }

    /// The URL armed for a background save, if any.
    #[must_use]
    pub fn armed_url(&self) -> Option<&str> {
        self.candidate
            .as_ref()
            .map(|candidate| candidate.url.as_str())
    }

    /// The status line Settings shows.
    #[must_use]
    pub fn status_label(&self) -> String {
        self.status.label()
    }

    /// True while a replay is downloading (Cancel applies).
    #[must_use]
    pub fn is_downloading(&self) -> bool {
        matches!(self.status, InternalStatus::Downloading { .. })
    }

    /// Project current replay-cache status, coverage, and storage without
    /// creating directories or mutating on-disk state.
    #[must_use]
    pub fn view(
        &self,
        current_source: Option<&PlaylistItem>,
        current_generation: u64,
        playing_cached: bool,
        current_format_selector: Option<&str>,
    ) -> ReplayCacheView {
        let stats = self.read_only_stats();
        let active_source_state = match current_source {
            None | Some(PlaylistItem::Local(_)) => ReplayCacheSourceState::None,
            Some(PlaylistItem::Url(url)) => {
                if playing_cached {
                    ReplayCacheSourceState::PlayingCached
                } else if self.private_session {
                    ReplayCacheSourceState::ExcludedPrivate
                } else if !self.enabled {
                    ReplayCacheSourceState::ExcludedDisabled
                } else if self.ineligible_generation == Some(current_generation) {
                    ReplayCacheSourceState::ExcludedIneligible
                } else if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.url == *url)
                {
                    ReplayCacheSourceState::Caching
                } else if self.has_cached_entry(url, current_format_selector) {
                    ReplayCacheSourceState::CachedReady
                } else if !is_public_http_url(url) {
                    ReplayCacheSourceState::ExcludedIneligible
                } else {
                    ReplayCacheSourceState::StreamingMiss
                }
            }
        };

        let (status, status_label, downloading, download_percent) = if self.private_session {
            (
                ReplayCacheStatusKind::Private,
                InternalStatus::Private.label(),
                false,
                None,
            )
        } else if !self.enabled {
            (
                ReplayCacheStatusKind::Disabled,
                InternalStatus::Disabled.label(),
                false,
                None,
            )
        } else if playing_cached && self.active.is_none() {
            (
                ReplayCacheStatusKind::PlayingCached,
                "Playing from replay cache".to_owned(),
                false,
                None,
            )
        } else {
            let kind = self.status.kind();
            let label = self.status.label();
            let downloading = matches!(self.status, InternalStatus::Downloading { .. });
            let percent = self.status.percent();
            (kind, label, downloading, percent)
        };

        let items_word = if stats.entry_count == 1 {
            "item"
        } else {
            "items"
        };
        let active_suffix = if stats.pinned_count > 0 {
            format!(", {} active", stats.pinned_count)
        } else {
            String::new()
        };
        let usage_label = format!(
            "{} of {} · {} {}{}",
            format_byte_size(stats.used_bytes),
            format_byte_size(stats.capacity_bytes),
            stats.entry_count,
            items_word,
            active_suffix
        );

        ReplayCacheView {
            enabled: self.enabled,
            private_session: self.private_session,
            status,
            status_label,
            downloading,
            download_percent,
            can_cancel: self.active.is_some(),
            can_clear: stats.entry_count > stats.pinned_count || stats.staged_bytes > 0,
            entry_count: stats.entry_count,
            pinned_count: stats.pinned_count,
            used_bytes: stats.used_bytes,
            staged_bytes: stats.staged_bytes,
            capacity_bytes: stats.capacity_bytes,
            usage_label,
            limit_options: replay_cache_limit_options(),
            active_source_state,
            active_source_label: active_source_state.label().to_owned(),
            last_notice: self.last_notice.clone(),
        }
    }

    /// Cancel any active download, wait for the worker thread, and clean up staging.
    pub fn shutdown(&mut self) {
        self.candidate = None;
        if let Some(mut active) = self.active.take() {
            active.control.cancel();
            if let Some(worker) = active.worker.take()
                && worker.thread().id() != thread::current().id()
            {
                let _ = worker.join();
            }
            self.abandon(active.staging);
        }
    }

    fn read_only_stats(&self) -> ReplayCacheStats {
        if let Some(cache) = self.cache.as_ref()
            && let Ok(stats) = cache.stats()
        {
            return stats;
        }
        if let Some(root) = self.root.as_deref() {
            return ReplayCache::inspect(root, self.capacity_bytes);
        }
        ReplayCacheStats {
            entry_count: 0,
            pinned_count: 0,
            used_bytes: 0,
            staged_bytes: 0,
            capacity_bytes: self.capacity_bytes,
        }
    }

    fn has_cached_entry(&self, url: &str, format_selector: Option<&str>) -> bool {
        self.cached_path(url, format_selector).is_some()
    }

    /// A non-pinning, read-only lookup for chapter decoders. It never starts a
    /// download. A subsequent Clear may remove the file before decoding.
    pub fn preview_path(&self, url: &str, format_selector: Option<&str>) -> Option<PathBuf> {
        if self.private_session || !self.enabled {
            return None;
        }
        self.cached_path(url, format_selector)
    }

    fn cached_path(&self, url: &str, format_selector: Option<&str>) -> Option<PathBuf> {
        let cache = self.cache.as_ref()?;
        let key = replay_source_key(url);
        cache.preview_path(&key, format_selector).or_else(|| {
            (key != url)
                .then(|| cache.preview_path(url, format_selector))
                .flatten()
        })
    }

    fn open_cache(&mut self) -> Option<&ReplayCache> {
        if self.cache.is_none() && !self.cache_open_attempted {
            self.cache_open_attempted = true;
            let Some(root) = self.root.clone() else {
                self.status =
                    InternalStatus::Error("Replay cache storage is unavailable".to_owned());
                return None;
            };
            match ReplayCache::open(&root, self.capacity_bytes) {
                Ok(cache) => {
                    if let Err(error) = cache.recover_abandoned(cache_owner_alive) {
                        eprintln!("Failed to reclaim abandoned replay files: {error}");
                    }
                    self.cache = Some(cache);
                }
                Err(error) => {
                    eprintln!("Failed to open replay cache: {error}");
                    self.status =
                        InternalStatus::Error("Replay cache storage is unavailable".to_owned());
                }
            }
        }
        self.cache.as_ref()
    }

    fn try_start(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        duration: Option<f64>,
        playing: bool,
        is_live: bool,
    ) -> bool {
        if self.active.is_some() || !playing {
            return false;
        }
        if is_live {
            if self.candidate.is_some() {
                self.candidate = None;
                self.ineligible_generation = Some(source_generation);
                return true;
            }
            return false;
        }
        let Some(_duration) = duration.filter(|d| d.is_finite() && *d > 0.0) else {
            return false;
        };
        let Some(candidate) = self.candidate.clone() else {
            return false;
        };
        if candidate.source_generation != source_generation
            || current_url != Some(candidate.url.as_str())
        {
            self.candidate = None;
            return false;
        }

        let Some(executable) = self.yt_dlp.clone() else {
            self.candidate = None;
            self.status = InternalStatus::ToolUnavailable;
            return true;
        };

        if self.has_cached_entry(&candidate.url, candidate.format_selector.as_deref()) {
            self.candidate = None;
            self.status = InternalStatus::Ready;
            return true;
        }
        if self
            .acquire(&candidate.url, candidate.format_selector.as_deref())
            .is_some()
        {
            self.candidate = None;
            self.status = InternalStatus::Ready;
            return true;
        }

        self.staging_sequence = self.staging_sequence.wrapping_add(1).max(1);
        let staging_id = DownloadJobId(self.staging_sequence);
        let Some(cache) = self.open_cache() else {
            self.candidate = None;
            return true;
        };
        let staging = match cache.begin_download_for_format(
            &replay_source_key(&candidate.url),
            staging_id,
            candidate.format_selector.as_deref(),
        ) {
            Ok(staging) => staging,
            Err(error) => {
                eprintln!("Failed to prepare replay download: {error}");
                self.status =
                    InternalStatus::Error("Replay cache could not prepare a download".to_owned());
                self.candidate = None;
                return true;
            }
        };

        let mut request = match MediaDownloadRequest::public_vod(
            candidate.url.clone(),
            staging.download_target(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            staging.max_bytes(),
        ) {
            Ok(request) => request,
            Err(error) => {
                self.abandon(staging);
                eprintln!("Replay download request was rejected: {error}");
                self.candidate = None;
                self.ineligible_generation = Some(source_generation);
                return true;
            }
        };
        request.format_selector = candidate.format_selector.clone();

        let job_id = DownloadJobId(self.next_job_id);
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        let control = Arc::new(DownloadControl::default());
        let worker_control = Arc::clone(&control);
        let events = Arc::clone(&self.events);
        let notify = Arc::clone(&self.notify);
        let js_runtime = self.js_runtime.clone();

        push_event(&events, &notify, MediaDownloadEvent::Started { job_id });

        let spawned = thread::Builder::new()
            .name(format!("okp-replay-dl-{}", job_id.0))
            .spawn(move || {
                let outcome = run_yt_dlp_download(
                    job_id,
                    &request,
                    &executable,
                    &js_runtime,
                    &worker_control,
                    &events,
                    &notify,
                );
                push_event(
                    &events,
                    &notify,
                    MediaDownloadEvent::Terminal { job_id, outcome },
                );
            });

        match spawned {
            Ok(worker) => {
                self.active = Some(ActiveReplayDownload {
                    job_id,
                    url: candidate.url,
                    staging,
                    control,
                    worker: Some(worker),
                    yielded: false,
                });
                self.candidate = None;
                self.status = InternalStatus::Downloading { percent: None };
                true
            }
            Err(error) => {
                self.abandon(staging);
                self.candidate = None;
                self.status = InternalStatus::Error(format!(
                    "Could not start replay download worker: {error}"
                ));
                true
            }
        }
    }

    fn drain_events(&mut self, allow_promotion: bool) -> (bool, Vec<String>) {
        let drained: Vec<MediaDownloadEvent> = {
            let mut queue = self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.drain(..).collect()
        };
        let mut changed = false;
        let mut notices = Vec::new();
        for event in drained {
            match event {
                MediaDownloadEvent::Started { .. } => {}
                MediaDownloadEvent::Progress(progress)
                    if self.active.as_ref().map(|a| a.job_id) == Some(progress.job_id) =>
                {
                    let next = InternalStatus::Downloading {
                        percent: progress.percent(),
                    };
                    if self.status != next {
                        self.status = next;
                        changed = true;
                    }
                }
                MediaDownloadEvent::Progress(_) => {}
                MediaDownloadEvent::Terminal { job_id, outcome }
                    if self.active.as_ref().map(|a| a.job_id) == Some(job_id) =>
                {
                    changed = true;
                    let mut active = self.active.take().expect("matching replay job");
                    if let Some(worker) = active.worker.take()
                        && worker.thread().id() != thread::current().id()
                    {
                        let _ = worker.join();
                    }
                    match outcome {
                        MediaDownloadOutcome::Completed(media) => {
                            if !allow_promotion {
                                self.abandon(active.staging);
                                continue;
                            }
                            let completed = self.open_cache().map(|cache| {
                                cache.complete_download(active.staging, media, unix_now_i64())
                            });
                            match completed {
                                Some(Ok(_)) => {
                                    self.status = InternalStatus::Ready;
                                    self.last_notice = Some("Replay ready for History".to_owned());
                                    notices.push("Replay ready for History".to_owned());
                                }
                                failed => {
                                    if let Some(Err(error)) = failed {
                                        eprintln!("Failed to promote replay download: {error}");
                                    }
                                    let message =
                                        "Downloaded replay could not be stored".to_owned();
                                    self.last_notice = Some(message.clone());
                                    self.status = InternalStatus::Error(message);
                                }
                            }
                        }
                        MediaDownloadOutcome::Cancelled => {
                            self.abandon(active.staging);
                            self.status = InternalStatus::Idle;
                            if active.yielded {
                                self.last_notice =
                                    Some("Replay skipped to protect playback".into());
                            } else {
                                self.last_notice = Some("Replay download canceled".to_owned());
                                notices.push("Replay download canceled".to_owned());
                            }
                        }
                        MediaDownloadOutcome::Rejected(reason) => {
                            self.abandon(active.staging);
                            self.status = InternalStatus::Idle;
                            eprintln!("Replay download excluded: {reason}");
                        }
                        MediaDownloadOutcome::Failed { message } => {
                            self.abandon(active.staging);
                            eprintln!("Replay download failed: {message}");
                            let display = replay_failure_label(&message).to_owned();
                            self.last_notice = Some(display.clone());
                            self.status = InternalStatus::Error(display);
                        }
                    }
                }
                MediaDownloadEvent::Terminal { .. } => {}
            }
        }
        (changed, notices)
    }

    fn abandon(&mut self, staging: ReplayCacheStaging) {
        if let Some(cache) = self.cache.as_ref() {
            if let Err(error) = cache.abandon_download(staging) {
                eprintln!("Failed to clean replay staging: {error}");
            }
        } else {
            drop(staging);
        }
    }
}

impl Drop for SessionReplayCache {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The status a failed replay download shows: what went wrong, in words the user
/// can act on, without the URL, title, exit status or `yt-dlp` output (#1239).
/// Playback is unaffected; only the offline copy is missing.
fn replay_failure_label(message: &str) -> &'static str {
    if message.starts_with(PROBE_FAILED_PREFIX) {
        "Replay not saved: yt-dlp could not read this video's details"
    } else if message == TOOL_UNAVAILABLE {
        "Replay not saved: yt-dlp could not be started"
    } else if message == REPLAY_LIMIT_MESSAGE {
        "Replay not saved: the video is larger than the replay cache limit"
    } else {
        "Replay download did not complete"
    }
}

fn unix_now_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn unix_now_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(1)
}

#[cfg(unix)]
fn cache_owner_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    // Signal zero performs a liveness check without signalling the process.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(not(unix))]
fn cache_owner_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_with(root: &Path, yt_dlp: Option<&str>) -> SessionReplayCache {
        SessionReplayCache::new(
            Some(root.to_path_buf()),
            true,
            1024 * 1024,
            yt_dlp.map(PathBuf::from),
            Arc::new(|| {}),
        )
    }

    #[test]
    fn a_refused_cached_selection_is_not_armed_again_this_session() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let url = "https://example.com/clip.mp4";

        cache.offer_stream(url.to_owned(), 1, None);
        assert!(cache.candidate.is_some(), "a direct clip is armed at first");

        cache.invalidate(url);
        cache.offer_stream(url.to_owned(), 2, None);
        assert!(
            cache.candidate.is_none(),
            "the refused selection must not re-cache"
        );

        cache.offer_stream("https://example.com/other.mp4".to_owned(), 3, None);
        assert!(cache.candidate.is_some(), "other URLs are unaffected");
    }

    /// The Linux player's scope: with `yt-dlp` every public HTTP(S) URL is a candidate,
    /// pages and direct files alike, manifests included (`yt-dlp` rejects live ones).
    #[test]
    fn with_yt_dlp_every_public_url_is_armed() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        assert_eq!(cache.status_label(), "Ready for eligible public videos");
        for url in [
            "https://www.youtube.com/watch?v=okvod12345",
            "https://cdn.example.test/clip.mp4",
            "https://cdn.example.test/vod/index.m3u8",
            "https://vimeo.com/123456",
        ] {
            cache.offer_stream(url.to_owned(), 1, None);
            assert_eq!(
                cache.candidate.as_ref().map(|c| c.url.as_str()),
                Some(url),
                "{url}"
            );
        }
        for url in [
            "file:///tmp/local.mp4",
            "https://user:pass@cdn.example.test/clip.mp4",
        ] {
            cache.offer_stream(url.to_owned(), 2, None);
            assert!(cache.candidate.is_none(), "{url}");
        }
        assert_eq!(cache.status_label(), "Ready for eligible public videos");
    }

    /// The Linux player's «yt-dlp is not installed» cases: from the start and for every
    /// URL, page or direct file, while the cache is on and the session is not private.
    #[test]
    fn without_yt_dlp_nothing_is_armed_and_the_status_says_so() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), None);
        assert_eq!(cache.status_label(), "yt-dlp is not installed");
        for url in [
            "https://www.youtube.com/watch?v=okvod12345",
            "https://cdn.example.test/clip.mp4",
        ] {
            cache.offer_stream(url.to_owned(), 1, None);
            assert!(cache.candidate.is_none(), "{url}");
            assert_eq!(cache.status_label(), "yt-dlp is not installed");
        }

        cache.set_enabled(false);
        assert_eq!(cache.status_label(), "Replay cache is off");
        cache.set_enabled(true);
        assert_eq!(cache.status_label(), "yt-dlp is not installed");
        cache.set_private(true);
        assert_eq!(cache.status_label(), "Paused for private session");
        cache.set_private(false);
        assert_eq!(cache.status_label(), "yt-dlp is not installed");

        assert!(cache.set_yt_dlp(Some(PathBuf::from("/usr/bin/yt-dlp"))));
        assert_eq!(cache.status_label(), "Ready for eligible public videos");
        cache.offer_stream("https://cdn.example.test/clip.mp4".to_owned(), 2, None);
        assert!(cache.candidate.is_some());
        assert!(cache.set_yt_dlp(None));
        assert_eq!(cache.status_label(), "yt-dlp is not installed");
    }

    #[test]
    fn switched_stream_remains_eligible_when_previous_download_finishes() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let url = "https://example.com/current";
        let previous = {
            let store = cache.open_cache().expect("cache opens");
            let completed = store.begin_download(url, DownloadJobId(1)).unwrap();
            let file = completed
                .download_target()
                .staging_directory
                .join("media.mp4");
            std::fs::write(&file, b"complete").unwrap();
            store
                .complete_download(
                    completed,
                    okp_core::media_download::DownloadedMedia::new(file, 8).unwrap(),
                    1,
                )
                .unwrap();
            store
                .begin_download("https://example.com/previous", DownloadJobId(2))
                .unwrap()
        };
        cache.active = Some(ActiveReplayDownload {
            job_id: DownloadJobId(2),
            url: "https://example.com/previous".to_owned(),
            staging: previous,
            control: Arc::new(DownloadControl::default()),
            worker: None,
            yielded: false,
        });
        cache.source_changed();
        cache.offer_stream(url.into(), 7, None);
        cache.try_start(7, Some(url), Some(30.0), true, false);
        assert_eq!(cache.active.as_ref().unwrap().job_id, DownloadJobId(2));
        let previous = cache.active.take().unwrap();
        cache.abandon(previous.staging);
        cache.poll(7, Some(url), Some(30.0), true, false);
        assert_eq!(cache.status_label(), "Replay ready for History");
        assert!(cache.candidate.is_none());
    }

    #[test]
    fn disabled_and_private_policy_survive_queued_download_terminal() {
        for private in [false, true] {
            let root = tempfile::tempdir().expect("cache dir");
            let mut cache = cache_with(root.path(), Some("/bin/false"));
            let url = "https://example.com/video";
            cache.offer_stream(url.into(), 1, None);
            cache.poll(1, Some(url), Some(30.0), true, false);
            if private {
                cache.set_private(true);
            } else {
                cache.set_enabled(false);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while cache.active.is_some() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
                cache.poll(1, Some(url), Some(30.0), true, false);
            }
            assert!(cache.active.is_none());
            assert_eq!(
                cache.status_label(),
                if private {
                    "Paused for private session"
                } else {
                    "Replay cache is off"
                }
            );
        }
    }

    /// Save video reuses a copy saved earlier even while caching is off, as on Linux;
    /// a private session never reads the cache.
    #[test]
    fn a_saved_copy_is_handed_out_while_caching_is_off() {
        let root = tempfile::tempdir().expect("cache dir");
        let url = "https://example.com/saved";
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        {
            let store = cache.open_cache().expect("cache opens");
            let staging = store.begin_download(url, DownloadJobId(1)).unwrap();
            let file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            std::fs::write(&file, b"complete").unwrap();
            store
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(file, 8).unwrap(),
                    1,
                )
                .unwrap();
        }
        cache.set_enabled(false);
        assert!(cache.acquire(url, None).is_some());
        cache.set_private(true);
        assert!(cache.acquire(url, None).is_none());
    }

    /// An open plays the saved copy only while caching is on and the private session is
    /// off. Save video still gets the copy while caching is off.
    #[test]
    fn an_open_plays_the_saved_copy_only_while_caching_is_on_and_not_private() {
        let root = tempfile::tempdir().expect("cache dir");
        let url = "https://example.com/saved";
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        {
            let store = cache.open_cache().expect("cache opens");
            let staging = store.begin_download(url, DownloadJobId(1)).unwrap();
            let file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            std::fs::write(&file, b"complete").unwrap();
            store
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(file, 8).unwrap(),
                    1,
                )
                .unwrap();
        }
        assert!(cache.open_replay(url, None).is_some());
        assert!(
            cache
                .open_replay("https://example.com/other", None)
                .is_none()
        );

        cache.set_enabled(false);
        assert!(
            cache.open_replay(url, None).is_none(),
            "caching off: the reopen streams"
        );
        assert!(
            cache.acquire(url, None).is_some(),
            "Save video still reuses it"
        );

        cache.set_enabled(true);
        cache.set_private(true);
        assert!(
            cache.open_replay(url, None).is_none(),
            "private session: the reopen streams"
        );
        cache.set_private(false);
        assert!(cache.open_replay(url, None).is_some());
    }

    /// A copy saved for one URL shape of a YouTube video plays for every other shape,
    /// and a copy filed under the exact URL before the key was normalised still plays.
    #[test]
    fn an_open_of_any_url_shape_of_a_saved_youtube_video_plays_the_copy() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let save = |cache: &mut SessionReplayCache, filed: &str, id: u64| {
            let store = cache.open_cache().expect("cache opens");
            let staging = store.begin_download(filed, DownloadJobId(id)).unwrap();
            let file = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            std::fs::write(&file, b"complete").unwrap();
            store
                .complete_download(
                    staging,
                    okp_core::media_download::DownloadedMedia::new(file, 8).unwrap(),
                    1,
                )
                .unwrap();
        };
        save(
            &mut cache,
            &replay_source_key("https://youtu.be/Tai4Dh1suDY?si=share"),
            1,
        );
        for shape in [
            "https://www.youtube.com/watch?v=Tai4Dh1suDY",
            "https://www.youtube.com/watch?v=Tai4Dh1suDY&pp=ygUFaGVsbG8%3D",
            "https://youtu.be/Tai4Dh1suDY",
        ] {
            assert!(cache.open_replay(shape, None).is_some(), "{shape}");
        }

        // An entry an earlier version filed under the exact URL it opened.
        let legacy = "https://www.youtube.com/watch?v=aaaaaaaaaaa&pp=old";
        save(&mut cache, legacy, 2);
        assert!(cache.open_replay(legacy, None).is_some());
        cache.invalidate(legacy);
        assert!(cache.open_replay(legacy, None).is_none(), "invalidated");
    }

    /// Clear leaves a download in progress alone, as on Linux.
    #[cfg(unix)]
    #[test]
    fn clear_keeps_a_running_download() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("cache dir");
        let slow = root.path().join("slow-yt-dlp");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cache = SessionReplayCache::new(
            Some(root.path().to_path_buf()),
            true,
            MAX_REPLAY_CACHE_CAPACITY_BYTES,
            Some(slow),
            Arc::new(|| {}),
        );
        let url = "https://cdn.example.test/clip.mp4";
        cache.offer_stream(url.to_owned(), 1, None);
        cache.poll(1, Some(url), Some(30.0), true, false);
        assert!(cache.is_downloading());
        assert_eq!(cache.status_label(), "Saving replay…");

        assert_eq!(
            cache.clear().as_deref(),
            Ok("Replay cache was already empty")
        );
        // A cancelled download would end within these polls.
        for _ in 0..25 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            cache.poll(1, Some(url), Some(30.0), true, false);
        }
        assert!(cache.is_downloading(), "Clear must not cancel the download");
        // Turning caching on while it is on leaves the download shown.
        cache.set_enabled(true);
        assert!(cache.is_downloading());
        assert_eq!(cache.status_label(), "Saving replay…");
        assert_eq!(cache.status_label(), "Saving replay…");
        cache.shutdown();
    }

    #[test]
    fn a_failed_probe_label_is_useful_and_never_carries_the_raw_message() {
        let probe = format!("{PROBE_FAILED_PREFIX} with exit status: 1 after 3 access step(s).");
        assert_eq!(
            replay_failure_label(&probe),
            "Replay not saved: yt-dlp could not read this video's details"
        );
        assert_eq!(
            replay_failure_label(TOOL_UNAVAILABLE),
            "Replay not saved: yt-dlp could not be started"
        );
        assert_eq!(
            replay_failure_label(REPLAY_LIMIT_MESSAGE),
            "Replay not saved: the video is larger than the replay cache limit"
        );
        assert_eq!(
            replay_failure_label("yt-dlp download failed with exit status: 1."),
            "Replay download did not complete"
        );
    }

    /// Two online items in a row whose metadata probe fails (#1239): neither is
    /// saved, the status says why without the URL or the tool's output, and the
    /// next item is offered and probed as usual.
    #[cfg(unix)]
    #[test]
    fn consecutive_items_whose_probe_fails_are_never_saved_and_report_a_sanitized_status() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::TempDir::new().unwrap();
        let log = root.path().join("runs.txt");
        let fake = root.path().join("fake-yt-dlp");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
                 echo 'ERROR: Private Fixture Title https://private.example.test/?sig=secret' >&2\n\
                 exit 1\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cache = SessionReplayCache::new(
            Some(root.path().to_path_buf()),
            true,
            MAX_REPLAY_CACHE_CAPACITY_BYTES,
            Some(fake),
            Arc::new(|| {}),
        );
        cache.set_tools(
            cache.yt_dlp().map(Path::to_path_buf),
            vec!["--js-runtimes".into(), "deno:/fixture/deno".into()],
        );

        let items = [
            "https://www.youtube.com/watch?v=fixture0001",
            "https://www.youtube.com/watch?v=fixture0002",
        ];
        for (generation, url) in (1u64..).zip(items) {
            cache.offer_stream(url.to_owned(), generation, None);
            cache.poll(generation, Some(url), Some(30.0), true, false);
            assert!(cache.is_downloading(), "{url} is probed in the background");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while cache.is_downloading() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the probe never ended"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
                cache.poll(generation, Some(url), Some(30.0), true, false);
            }
            let label = cache.status_label();
            assert_eq!(
                label,
                "Replay not saved: yt-dlp could not read this video's details"
            );
            for leak in [
                "youtube",
                "fixture",
                "Private",
                "secret",
                "exit status",
                "ERROR",
            ] {
                assert!(!label.contains(leak), "{leak:?} leaked into {label:?}");
            }
            assert!(!cache.has_cached_entry(url, None), "{url} was never saved");
            assert!(cache.acquire(url, None).is_none());
            let stats = cache.read_only_stats();
            assert_eq!(stats.entry_count, 0);
            assert_eq!(stats.staged_bytes, 0, "the failed staging is removed");
        }
        // Three public steps per item (plain, JavaScript runtime, alternative
        // clients), and never a download.
        let runs = std::fs::read_to_string(&log).unwrap();
        let runs: Vec<&str> = runs.lines().collect();
        assert_eq!(runs.len(), 6, "{runs:?}");
        assert!(runs.iter().all(|run| run.contains("--dump-single-json")));
        cache.shutdown();
    }
}
