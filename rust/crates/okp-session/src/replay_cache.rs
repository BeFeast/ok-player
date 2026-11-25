//! Portable replay-cache coordinator and background downloader for [`crate::Session`].
//!
//! All eligibility, capacity enforcement, pin accounting, privacy suppression,
//! direct HTTP(S) downloads, and safe `yt-dlp` process-group downloads live here
//! and in [`okp_core::replay_cache`]. Native shells only render [`ReplayCacheView`]
//! and dispatch [`ReplayCacheAction`].

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadRejection, DownloadedMedia,
    MediaDownloadEvent, MediaDownloadOutcome, MediaDownloadProgress, MediaDownloadRequest,
};
use okp_core::playlist::PlaylistItem;
use okp_core::replay_cache::{
    self, AcquiredReplay, MAX_REPLAY_CACHE_CAPACITY_BYTES, MIN_REPLAY_CACHE_CAPACITY_BYTES,
    ReplayCache, ReplayCacheLimitOption, ReplayCacheStaging, ReplayCacheStats, format_byte_size,
    is_direct_replay_eligible, replay_cache_limit_options,
};
use okp_core::url_resolver;
use serde::{Deserialize, Serialize};

pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(300);
const MAX_PROBE_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;
const PROGRESS_PREFIX: &str = "OKP-PROGRESS\t";
const OUTPUT_PREFIX: &str = "OKP-OUTPUT\t";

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
            Self::Idle => "Ready for eligible online videos".to_owned(),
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

#[derive(Default)]
struct DownloadControl {
    cancelled: AtomicBool,
    #[cfg(unix)]
    process_group: Mutex<Option<libc::pid_t>>,
}

impl DownloadControl {
    fn cancel(&self) -> bool {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return false;
        }
        #[cfg(unix)]
        self.signal_process_group(libc::SIGTERM);
        true
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    #[cfg(unix)]
    fn register(&self, pid: u32) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid)
            .map_err(|_| io::Error::other("child process id is outside pid_t range"))?;
        *self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pid);
        if self.is_cancelled() {
            self.signal_process_group(libc::SIGTERM);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn clear(&self, pid: u32) {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        let mut active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *active == Some(pid) {
            *active = None;
        }
    }

    #[cfg(unix)]
    fn signal_process_group(&self, signal: libc::c_int) {
        let active = self
            .process_group
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pid) = *active {
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }
}

struct ActiveReplayDownload {
    job_id: DownloadJobId,
    url: String,
    staging: ReplayCacheStaging,
    control: Arc<DownloadControl>,
    worker: Option<JoinHandle<()>>,
}

/// Session-owned replay cache runtime: policy, lazy storage, background
/// downloads, eviction, and view projection.
pub(crate) struct SessionReplayCache {
    root: Option<PathBuf>,
    enabled: bool,
    capacity_bytes: u64,
    private_session: bool,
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
}

pub(crate) struct PollOutcome {
    pub(crate) changed: bool,
    pub(crate) notices: Vec<String>,
}

impl SessionReplayCache {
    pub(crate) fn new(
        cache_dir: Option<PathBuf>,
        enabled: bool,
        capacity_bytes: u64,
        notify: Notify,
    ) -> Self {
        let capacity_bytes = capacity_bytes.clamp(
            MIN_REPLAY_CACHE_CAPACITY_BYTES,
            MAX_REPLAY_CACHE_CAPACITY_BYTES,
        );
        let status = if enabled {
            InternalStatus::Idle
        } else {
            InternalStatus::Disabled
        };
        Self {
            root: cache_dir.map(|dir| dir.join("replay-cache")),
            enabled,
            capacity_bytes,
            private_session: false,
            cache: None,
            cache_open_attempted: false,
            candidate: None,
            active: None,
            events: Arc::new(Mutex::new(VecDeque::new())),
            notify,
            staging_sequence: unix_now_u64(),
            next_job_id: 1,
            status,
            ineligible_generation: None,
            last_notice: None,
        }
    }

    #[must_use]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub(crate) fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }

    /// Update the enabled flag. Turning off immediately cancels active downloads
    /// and disarms any pending candidate.
    pub(crate) fn set_enabled(&mut self, enabled: bool) -> bool {
        let changed = self.enabled != enabled;
        self.enabled = enabled;
        if enabled {
            if !self.private_session && matches!(self.status, InternalStatus::Disabled) {
                self.status = InternalStatus::Idle;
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
    pub(crate) fn set_capacity(&mut self, max_bytes: u64) -> Result<usize, String> {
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
    pub(crate) fn set_private(&mut self, private: bool) -> bool {
        if self.private_session == private {
            return false;
        }
        self.private_session = private;
        if private {
            self.candidate = None;
            self.cancel_active();
            self.status = InternalStatus::Private;
        } else {
            self.status = if self.enabled {
                InternalStatus::Idle
            } else {
                InternalStatus::Disabled
            };
        }
        true
    }

    /// Called when the active media source is replaced or closed.
    pub(crate) fn source_changed(&mut self) {
        self.candidate = None;
        self.ineligible_generation = None;
    }

    /// Arm an eligible online URL so `poll` can start a background download once
    /// playback proves a finite on-demand duration.
    pub(crate) fn offer_stream(
        &mut self,
        url: String,
        source_generation: u64,
        format_selector: Option<String>,
        yt_dlp_available: bool,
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
        let needs_extractor = url_resolver::needs_yt_dlp(&url);
        if needs_extractor {
            if !yt_dlp_available {
                self.status = InternalStatus::ToolUnavailable;
                return;
            }
        } else if !is_direct_replay_eligible(&url) {
            self.ineligible_generation = Some(source_generation);
            if self.active.is_none() {
                self.status = InternalStatus::Idle;
            }
            return;
        }
        if self.active.is_none() {
            self.status = InternalStatus::Idle;
        }
        self.candidate = Some(StreamCandidate {
            url,
            source_generation,
            format_selector,
        });
    }

    /// Attempt to acquire a valid, pinned local replay for `source_url`.
    /// Never opens or touches disk during Private Session or when disabled or
    /// when the cache directory does not exist yet.
    pub(crate) fn acquire(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        if self.private_session || !self.enabled {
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

    /// Invalidate a cached entry that failed playback so fallback streams fresh.
    pub(crate) fn invalidate(&mut self, source_url: &str) {
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            return;
        }
        let Some(cache) = self.open_cache() else {
            return;
        };
        if let Err(error) = cache.invalidate(source_url) {
            eprintln!("Failed to invalidate replay cache entry: {error}");
        }
        self.last_notice = Some("Cached replay unavailable — streaming instead".to_owned());
    }

    /// Cancel an active background download, returning true if one was running.
    pub(crate) fn cancel_active(&mut self) -> bool {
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
    /// touching pinned active files or non-owned files.
    pub(crate) fn clear(&mut self) -> Result<String, String> {
        self.candidate = None;
        self.cancel_active();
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
        if !self.private_session && self.enabled && self.active.is_none() {
            self.status = InternalStatus::Idle;
        }
        self.last_notice = Some(notice.clone());
        Ok(notice)
    }

    /// Drive candidate admission and drain background worker events.
    pub(crate) fn poll(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        duration: Option<f64>,
        playing: bool,
        is_live: bool,
        yt_dlp_executable: Option<PathBuf>,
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
            if self.try_start(
                source_generation,
                current_url,
                duration,
                playing,
                is_live,
                yt_dlp_executable,
            ) {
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

    /// Project current replay-cache status, coverage, and storage without
    /// creating directories or mutating on-disk state.
    #[must_use]
    pub(crate) fn view(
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
                } else if !is_direct_replay_eligible(url) && !url_resolver::needs_yt_dlp(url) {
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
    pub(crate) fn shutdown(&mut self) {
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
        if let Some(cache) = self.cache.as_ref() {
            return cache.contains_for_format(url, format_selector);
        }
        false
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
        yt_dlp_executable: Option<PathBuf>,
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

        let needs_extractor = url_resolver::needs_yt_dlp(&candidate.url);
        let extractor_bin = if needs_extractor {
            match yt_dlp_executable {
                Some(path) => Some(path),
                None => {
                    self.candidate = None;
                    self.status = InternalStatus::ToolUnavailable;
                    return true;
                }
            }
        } else {
            if !is_direct_replay_eligible(&candidate.url) {
                self.candidate = None;
                self.ineligible_generation = Some(source_generation);
                return true;
            }
            None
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
            &candidate.url,
            staging_id,
            candidate.format_selector.as_deref(),
        ) {
            Ok(staging) => staging,
            Err(error) => {
                eprintln!("Failed to prepare replay download: {error}");
                self.status =
                    InternalStatus::Error("Replay cache is full with active files".to_owned());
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

        push_event(&events, &notify, MediaDownloadEvent::Started { job_id });

        let spawned = thread::Builder::new()
            .name(format!("okp-replay-dl-{}", job_id.0))
            .spawn(move || {
                let outcome = if let Some(executable) = extractor_bin {
                    run_yt_dlp_download(
                        job_id,
                        &request,
                        &executable,
                        &worker_control,
                        &events,
                        &notify,
                    )
                } else {
                    replay_cache::download_direct_http_media(
                        &request,
                        job_id,
                        &worker_control.cancelled,
                        &mut |progress| {
                            push_event(&events, &notify, MediaDownloadEvent::Progress(progress));
                        },
                    )
                };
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
                                Some(Err(error)) => {
                                    eprintln!("Failed to promote replay download: {error}");
                                    let message = if error.to_string().contains("capacity")
                                        || error.to_string().contains("size")
                                    {
                                        "Exceeds replay cache limit".to_owned()
                                    } else {
                                        "Downloaded replay could not be stored".to_owned()
                                    };
                                    self.last_notice = Some(message.clone());
                                    self.status = InternalStatus::Error(message);
                                }
                                None => {
                                    let message = "Replay cache storage is unavailable".to_owned();
                                    self.last_notice = Some(message.clone());
                                    self.status = InternalStatus::Error(message);
                                }
                            }
                        }
                        MediaDownloadOutcome::Cancelled => {
                            self.abandon(active.staging);
                            self.status = InternalStatus::Idle;
                            self.last_notice = Some("Replay download canceled".to_owned());
                            notices.push("Replay download canceled".to_owned());
                        }
                        MediaDownloadOutcome::Rejected(reason) => {
                            self.abandon(active.staging);
                            self.status = InternalStatus::Idle;
                            eprintln!("Replay download excluded: {reason}");
                        }
                        MediaDownloadOutcome::Failed { message } => {
                            self.abandon(active.staging);
                            eprintln!("Replay download failed: {message}");
                            let display = if message.contains("limit") {
                                "Exceeds replay cache limit".to_owned()
                            } else {
                                "Replay download did not complete".to_owned()
                            };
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

fn push_event(
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    event: MediaDownloadEvent,
) {
    events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push_back(event);
    notify();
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

// ---------------------------------------------------------------------------
// Portable yt-dlp subprocess downloader (lifted from okp-linux-gtk/media_download.rs,
// Unix process-group cancellation safe on both Linux and macOS).
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ProcessFailure {
    Cancelled,
    ToolUnavailable,
    OutputLimit,
    Io,
    Exit(ExitStatus),
}

#[derive(Debug, Default)]
struct ProbeResult {
    playlist: bool,
    live: bool,
}

fn run_yt_dlp_download(
    job_id: DownloadJobId,
    request: &MediaDownloadRequest,
    executable: &Path,
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
) -> MediaDownloadOutcome {
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }
    if let Err(rejection) = MediaDownloadRequest::public_vod(
        request.source_url.clone(),
        request.target.clone(),
        request.purpose,
        request.container,
        request.max_bytes,
    ) {
        return MediaDownloadOutcome::Rejected(rejection);
    }

    let probe = match probe_source(executable, request, control) {
        Ok(probe) => probe,
        Err(ProcessFailure::Cancelled) => return MediaDownloadOutcome::Cancelled,
        Err(ProcessFailure::ToolUnavailable) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp could not be started".to_owned(),
            };
        }
        Err(ProcessFailure::OutputLimit) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp metadata exceeded limit".to_owned(),
            };
        }
        Err(ProcessFailure::Io) => {
            return MediaDownloadOutcome::Failed {
                message: "The media metadata probe failed".to_owned(),
            };
        }
        Err(ProcessFailure::Exit(status)) => {
            return MediaDownloadOutcome::Failed {
                message: format!("yt-dlp metadata probe failed with {status}"),
            };
        }
    };
    if probe.playlist {
        return MediaDownloadOutcome::Rejected(DownloadRejection::Playlist);
    }
    if probe.live {
        return MediaDownloadOutcome::Rejected(DownloadRejection::LiveStream);
    }
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }

    let output_path = match download_with_yt_dlp(
        executable,
        request,
        job_id,
        control,
        events,
        notify,
        &request.target.staging_directory,
    ) {
        Ok(path) => path,
        Err(ProcessFailure::Cancelled) => return MediaDownloadOutcome::Cancelled,
        Err(ProcessFailure::ToolUnavailable) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp could not be started".to_owned(),
            };
        }
        Err(ProcessFailure::OutputLimit) => {
            return MediaDownloadOutcome::Failed {
                message: "Exceeds replay cache limit".to_owned(),
            };
        }
        Err(ProcessFailure::Io) => {
            return MediaDownloadOutcome::Failed {
                message: "The media download failed".to_owned(),
            };
        }
        Err(ProcessFailure::Exit(status)) => {
            return MediaDownloadOutcome::Failed {
                message: format!("yt-dlp download failed with {status}"),
            };
        }
    };

    let media = match validate_completed_output(
        &request.target.staging_directory,
        &request.target.file_stem,
        output_path.as_deref(),
        request.max_bytes,
    ) {
        Ok(media) => media,
        Err(CompletedOutputError::TooLarge) => {
            return MediaDownloadOutcome::Failed {
                message: "Exceeds replay cache limit".to_owned(),
            };
        }
        Err(CompletedOutputError::Invalid) => {
            return MediaDownloadOutcome::Failed {
                message: "yt-dlp did not produce one safe completed media file".to_owned(),
            };
        }
    };
    if control.is_cancelled() {
        return MediaDownloadOutcome::Cancelled;
    }
    if let Err(error) = retain_only(&request.target.staging_directory, &media.path) {
        eprintln!("Failed to clean yt-dlp staging intermediates: {error}");
        return MediaDownloadOutcome::Failed {
            message: "The completed download could not be finalized safely".to_owned(),
        };
    }
    MediaDownloadOutcome::Completed(media)
}

fn base_yt_dlp_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--ignore-config")
        .arg("--no-config-locations")
        .arg("--no-cookies")
        .arg("--no-cookies-from-browser")
        .arg("--no-cache-dir")
        .arg("--no-playlist")
        .arg("--no-mark-watched")
        .arg("--no-color");
    command
}

fn probe_source(
    executable: &Path,
    request: &MediaDownloadRequest,
    control: &Arc<DownloadControl>,
) -> Result<ProbeResult, ProcessFailure> {
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--flat-playlist")
        .arg("--playlist-items")
        .arg("1")
        .arg("--dump-single-json")
        .arg("--skip-download")
        .arg("--")
        .arg(&request.source_url);

    let mut child = spawn_grouped(&mut command, control)?;
    let stdout = child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = child.stderr.take().ok_or(ProcessFailure::Io)?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, MAX_PROBE_OUTPUT_BYTES));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = monitor_child(&mut child, control, None);
    let stdout = stdout_reader
        .join()
        .map_err(|_| ProcessFailure::Io)?
        .map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => ProcessFailure::OutputLimit,
            _ => ProcessFailure::Io,
        })?;
    let _ = stderr_reader.join();
    let status = status?;
    if !status.success() {
        return Err(ProcessFailure::Exit(status));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&stdout).map_err(|_| ProcessFailure::Io)?;
    let kind = value
        .get("_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let playlist = kind.eq_ignore_ascii_case("playlist")
        || value
            .get("entries")
            .is_some_and(serde_json::Value::is_array);
    let live_status = value
        .get("live_status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let live = value
        .get("is_live")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || matches!(live_status, "is_live" | "is_upcoming" | "post_live");
    Ok(ProbeResult { playlist, live })
}

fn download_with_yt_dlp(
    executable: &Path,
    request: &MediaDownloadRequest,
    job_id: DownloadJobId,
    control: &Arc<DownloadControl>,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    staging: &Path,
) -> Result<Option<PathBuf>, ProcessFailure> {
    let output_template = format!("{}.%(ext)s", request.target.file_stem);
    let mut command = base_yt_dlp_command(executable);
    command
        .arg("--match-filters")
        .arg("!is_live")
        .arg("--abort-on-error")
        .arg("--max-filesize")
        .arg(request.max_bytes.to_string())
        .arg("--format")
        .arg(
            request
                .format_selector
                .as_deref()
                .unwrap_or("bestvideo+bestaudio/best"),
        )
        .arg("--paths")
        .arg(staging)
        .arg("--output")
        .arg(output_template)
        .arg("--newline")
        .arg("--progress")
        .arg("--progress-delta")
        .arg("0.1")
        .arg("--progress-template")
        .arg(format!(
            "download:{PROGRESS_PREFIX}%(progress.downloaded_bytes)s\t%(progress.total_bytes)s\t%(progress.total_bytes_estimate)s"
        ))
        .arg("--print")
        .arg(format!("after_move:{OUTPUT_PREFIX}%(filepath)j"))
        .arg("--")
        .arg(&request.source_url);

    let mut child = spawn_grouped(&mut command, control)?;
    let stdout = child.stdout.take().ok_or(ProcessFailure::Io)?;
    let stderr = child.stderr.take().ok_or(ProcessFailure::Io)?;
    let output_path = Arc::new(Mutex::new(None));
    let reader_output = Arc::clone(&output_path);
    let reader_events = Arc::clone(events);
    let reader_notify = Arc::clone(notify);
    let stdout_reader = thread::spawn(move || {
        read_download_output(
            stdout,
            job_id,
            &reader_events,
            &reader_notify,
            &reader_output,
        )
    });
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = monitor_child(&mut child, control, Some((staging, request.max_bytes)));
    let reader = stdout_reader
        .join()
        .map_err(|_| ProcessFailure::Io)?
        .map_err(|_| ProcessFailure::Io);
    let _ = stderr_reader.join();
    let status = status?;
    reader?;
    if !status.success() {
        return Err(ProcessFailure::Exit(status));
    }
    let path = output_path
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(path)
}

fn spawn_grouped(
    command: &mut Command,
    control: &Arc<DownloadControl>,
) -> Result<Child, ProcessFailure> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() == 1 {
                    libc::raise(libc::SIGKILL);
                }
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|error| {
        if matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
        ) {
            ProcessFailure::ToolUnavailable
        } else {
            ProcessFailure::Io
        }
    })?;
    #[cfg(unix)]
    if control.register(child.id()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProcessFailure::Io);
    }
    Ok(child)
}

fn monitor_child(
    child: &mut Child,
    control: &Arc<DownloadControl>,
    staged_limit: Option<(&Path, u64)>,
) -> Result<ExitStatus, ProcessFailure> {
    #[cfg(unix)]
    let pid = child.id();
    let mut stopping_since = None;
    let mut limit_exceeded = false;
    loop {
        if let Some((directory, limit)) = staged_limit {
            match directory_bytes(directory, limit) {
                Ok(bytes) if bytes > limit => limit_exceeded = true,
                Ok(_) => {}
                Err(_) => limit_exceeded = true,
            }
        }
        if control.is_cancelled() || limit_exceeded {
            let started = stopping_since.get_or_insert_with(|| {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGTERM);
                #[cfg(not(unix))]
                let _ = child.kill();
                Instant::now()
            });
            if started.elapsed() >= PROCESS_TERM_GRACE {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGKILL);
                #[cfg(not(unix))]
                let _ = child.kill();
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if control.is_cancelled() || limit_exceeded || !status.success() {
                    #[cfg(unix)]
                    control.signal_process_group(libc::SIGKILL);
                }
                #[cfg(unix)]
                control.clear(pid);
                if control.is_cancelled() {
                    return Err(ProcessFailure::Cancelled);
                }
                if limit_exceeded {
                    return Err(ProcessFailure::OutputLimit);
                }
                return Ok(status);
            }
            Ok(None) => thread::sleep(PROCESS_POLL_INTERVAL),
            Err(_) => {
                #[cfg(unix)]
                control.signal_process_group(libc::SIGKILL);
                let _ = child.wait();
                #[cfg(unix)]
                control.clear(pid);
                return if control.is_cancelled() {
                    Err(ProcessFailure::Cancelled)
                } else {
                    Err(ProcessFailure::Io)
                };
            }
        }
    }
}

fn read_bounded(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut overflow = false;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if output.len().saturating_add(read) <= limit {
            output.extend_from_slice(&buffer[..read]);
        } else {
            overflow = true;
        }
    }
    if overflow {
        Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "process output exceeded limit",
        ))
    } else {
        Ok(output)
    }
}

fn read_download_output(
    stdout: impl Read,
    job_id: DownloadJobId,
    events: &Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    notify: &Notify,
    output_path: &Mutex<Option<PathBuf>>,
) -> io::Result<()> {
    let mut last_downloaded_bytes = 0;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        if let Some(mut progress) = parse_progress_line(job_id, &line) {
            last_downloaded_bytes = last_downloaded_bytes.max(progress.downloaded_bytes);
            progress.downloaded_bytes = last_downloaded_bytes;
            push_event(events, notify, MediaDownloadEvent::Progress(progress));
        } else if let Some(path) = parse_output_line(&line) {
            *output_path
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
        }
    }
    Ok(())
}

fn parse_progress_line(job_id: DownloadJobId, line: &str) -> Option<MediaDownloadProgress> {
    let fields: Vec<&str> = line.strip_prefix(PROGRESS_PREFIX)?.split('\t').collect();
    if fields.len() != 3 {
        return None;
    }
    let downloaded_bytes = parse_optional_u64(fields[0])?;
    let total_bytes = parse_optional_u64(fields[1]).or_else(|| parse_optional_u64(fields[2]));
    Some(MediaDownloadProgress {
        job_id,
        downloaded_bytes,
        total_bytes,
    })
}

fn parse_optional_u64(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("na") || value.eq_ignore_ascii_case("none") {
        None
    } else {
        value.parse().ok()
    }
}

fn parse_output_line(line: &str) -> Option<PathBuf> {
    let encoded = line.strip_prefix(OUTPUT_PREFIX)?;
    serde_json::from_str::<String>(encoded)
        .ok()
        .map(PathBuf::from)
}

fn directory_bytes(root: &Path, stop_after: u64) -> io::Result<u64> {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "download staging contains a symlink",
                ));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
                if total > stop_after {
                    return Ok(total);
                }
            }
        }
    }
    Ok(total)
}

enum CompletedOutputError {
    Invalid,
    TooLarge,
}

fn validate_completed_output(
    staging: &Path,
    file_stem: &str,
    reported: Option<&Path>,
    max_bytes: u64,
) -> Result<DownloadedMedia, CompletedOutputError> {
    let reported = reported.ok_or(CompletedOutputError::Invalid)?;
    let path = if reported.is_absolute() {
        reported.to_path_buf()
    } else {
        staging.join(reported)
    };
    let metadata = fs::symlink_metadata(&path).map_err(|_| CompletedOutputError::Invalid)?;
    if !metadata.file_type().is_file() || metadata.len() == 0 {
        return Err(CompletedOutputError::Invalid);
    }
    if metadata.len() > max_bytes
        || directory_bytes(staging, max_bytes).map_err(|_| CompletedOutputError::Invalid)?
            > max_bytes
    {
        return Err(CompletedOutputError::TooLarge);
    }
    let canonical_staging = fs::canonicalize(staging).map_err(|_| CompletedOutputError::Invalid)?;
    let canonical_path = fs::canonicalize(&path).map_err(|_| CompletedOutputError::Invalid)?;
    if canonical_path.parent() != Some(canonical_staging.as_path()) {
        return Err(CompletedOutputError::Invalid);
    }
    let extension = canonical_path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 16
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .ok_or(CompletedOutputError::Invalid)?;
    let expected_name = format!("{file_stem}.{extension}");
    if canonical_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(CompletedOutputError::Invalid);
    }
    Ok(DownloadedMedia {
        path: canonical_path,
        byte_len: metadata.len(),
        extension,
    })
}

fn retain_only(staging: &Path, retained: &Path) -> io::Result<()> {
    let canonical_staging = fs::canonicalize(staging)?;
    for entry in fs::read_dir(&canonical_staging)? {
        let entry = entry?;
        if entry.path() == retained {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
