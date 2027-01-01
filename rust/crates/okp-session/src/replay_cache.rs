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

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadedMedia, MediaDownloadEvent,
    MediaDownloadOutcome, MediaDownloadRequest, is_public_http_url,
};
use okp_core::playlist::PlaylistItem;
use okp_core::replay_cache::{
    AcquiredReplay, MAX_REPLAY_CACHE_CAPACITY_BYTES, MIN_REPLAY_CACHE_CAPACITY_BYTES,
    PARTIAL_COPY_CONTINUE_LEAD_SECONDS, PartialCopy, PartialCopyRules, PinnedReplayCandidate,
    QuarantineVersion, ReplayCache, ReplayCacheClear, ReplayCacheLimitOption, ReplayCacheStaging,
    ReplayCacheStats, ReplayIntegrityVerdict, VerifiedReplay, format_byte_size,
    replay_cache_limit_options, replay_source_key, verify_pinned_candidate,
};
use okp_core::replay_handoff::{
    CachedMediaMetadata, PlaybackDemand, ReplayDownloadScheduler, ScheduleAction,
};
use serde::{Deserialize, Serialize};

use crate::media_download::{
    CachedReplayProbe, CompletedReplayDownload, DownloadControl, INCOMPLETE_MEDIA_MESSAGE, Notify,
    PROBE_FAILED_PREFIX, REPLAY_LIMIT_MESSAGE, TOOL_UNAVAILABLE, is_non_transient_failure,
    push_event, run_yt_dlp_replay_download_with_cookies,
};
use crate::replay_share::{
    CacheSeat, HandedDownload, SharedOutcome, SharedReplayDownload, SharedSource,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadyReplayHandoff {
    pub(crate) url: String,
    pub(crate) source_generation: u64,
    pub(crate) format_selector: Option<String>,
    pub(crate) metadata: Option<CachedMediaMetadata>,
}

struct ResumableReplayDownload {
    url: String,
    source_key: String,
    source_generation: u64,
    format_selector: Option<String>,
    staging: ReplayCacheStaging,
    cached_probe: Option<CachedReplayProbe>,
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
    source_key: String,
    source_generation: u64,
    format_selector: Option<String>,
    staging: ReplayCacheStaging,
    control: Arc<DownloadControl>,
    probe_slot: Arc<Mutex<Option<CachedReplayProbe>>>,
    worker: Option<JoinHandle<()>>,
    yielded: bool,
    disarmed: bool,
    cancelled_by_user: bool,
    /// The worker was given the viewer's own cookies.
    with_cookies: bool,
    /// The explicit Save that waits for this download too.
    share: Option<CacheSeat>,
}

impl ActiveReplayDownload {
    fn is_shared(&self) -> bool {
        self.share.as_ref().is_some_and(CacheSeat::is_wanted)
    }

    fn is_shared_for_good(&self) -> bool {
        self.share.as_ref().is_some_and(CacheSeat::is_confirmed)
    }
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
    /// Optional fallback YouTube cookie arguments (`--cookies` / `--cookies-from-browser`)
    /// used only in non-private sessions when unauthenticated probes hit a YouTube bot wall.
    youtube_cookie_args: Vec<String>,
    cache: Option<ReplayCache>,
    cache_open_attempted: bool,
    current_generation: u64,
    disarmed_generation: Option<u64>,
    candidate: Option<StreamCandidate>,
    active: Option<ActiveReplayDownload>,
    resumable: Option<ResumableReplayDownload>,
    scheduler: ReplayDownloadScheduler,
    eof_observed_generation: Option<u64>,
    resumable_wake_at: Option<Instant>,
    scheduler_abandoned: bool,
    ready_for_handoff: Option<ReadyReplayHandoff>,
    events: Arc<Mutex<VecDeque<MediaDownloadEvent>>>,
    completed_meta: Arc<Mutex<HashMap<DownloadJobId, CompletedReplayDownload>>>,
    notify: Notify,
    staging_sequence: u64,
    next_job_id: u64,
    status: InternalStatus,
    ineligible_generation: Option<u64>,
    last_notice: Option<String>,
    /// The page URL and format selector of the replay handed out last, so a rejection
    /// reported by URL alone can name the selection the engine refused.
    acquired: Option<(String, Option<String>)>,
    /// The copy [`Self::open_replay`] handed out last, while a worker still reads it through.
    open_check: Option<OpenCheck>,
    /// Selections whose cached file the engine refused this session. Streaming still
    /// works for them; downloading the same selection again would only produce the same
    /// unusable file, so it is not armed until the selector changes or the app restarts.
    rejected: HashSet<(String, Option<String>)>,
    /// Versioned candidates temporarily rejected for the current playback intent (e.g.
    /// missing a requested audio track) without deleting an otherwise valid cache file.
    temporarily_rejected_versions: Vec<(String, Option<String>, QuarantineVersion)>,
    /// The page and selection whose download the viewer cancelled. It is not started
    /// again until the viewer opens a page.
    cancelled_by_viewer: Option<(String, Option<String>)>,
    /// A cancelled download went over to a Save, so no worker will report the cancel here.
    /// The next poll does.
    cancel_to_report: bool,
}

/// A whole saved copy being read on a worker while it already plays. Dropping it stops the worker.
struct OpenCheck {
    path: PathBuf,
    cancelled: Arc<AtomicBool>,
    verdict: mpsc::Receiver<(PinnedReplayCandidate, ReplayIntegrityVerdict)>,
}

impl Drop for OpenCheck {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

enum PinLookup {
    Hit(Box<PinnedReplayCandidate>),
    TemporarilyRejected,
    Miss,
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
            youtube_cookie_args: Vec::new(),
            cache: None,
            cache_open_attempted: false,
            current_generation: 0,
            disarmed_generation: None,
            candidate: None,
            active: None,
            resumable: None,
            scheduler: ReplayDownloadScheduler::new(),
            eof_observed_generation: None,
            resumable_wake_at: None,
            scheduler_abandoned: false,
            ready_for_handoff: None,
            events: Arc::new(Mutex::new(VecDeque::new())),
            completed_meta: Arc::new(Mutex::new(HashMap::new())),
            notify,
            staging_sequence: unix_now_u64(),
            next_job_id: 1,
            status: InternalStatus::Idle,
            ineligible_generation: None,
            last_notice: None,
            acquired: None,
            open_check: None,
            rejected: HashSet::new(),
            temporarily_rejected_versions: Vec::new(),
            cancelled_by_viewer: None,
            cancel_to_report: false,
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
        if self.yt_dlp.is_none() {
            self.resumable = None;
            self.reset_scheduler();
        }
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

    /// Configure fallback YouTube cookie arguments for non-private replay downloads
    /// when unauthenticated probes are blocked by YouTube's bot check.
    pub fn set_youtube_cookies(
        &mut self,
        cookies: Option<&okp_core::youtube_access::ExternalCookies>,
    ) {
        self.youtube_cookie_args = crate::media_download::youtube_cookie_args(cookies);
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
            self.open_check = None;
            self.candidate = None;
            self.resumable = None;
            self.ready_for_handoff = None;
            self.reset_scheduler();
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
            self.open_check = None;
            self.candidate = None;
            self.resumable = None;
            self.ready_for_handoff = None;
            self.reset_scheduler();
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
        self.disarmed_generation = None;
        self.ready_for_handoff = None;
        if self.resumable.is_none() {
            self.reset_scheduler();
        }
    }

    /// Disarm Replay Cache arming, resumables, and handoff for `generation`.
    pub(crate) fn disarm_generation(&mut self, generation: u64) {
        self.current_generation = generation;
        self.disarm_current();
    }

    /// Disarm Replay Cache downloads, resumables, and local handoff for the active
    /// source (e.g. authenticated/isolated opens or live streams).
    pub(crate) fn disarm_current(&mut self) {
        self.candidate = None;
        self.resumable = None;
        self.ready_for_handoff = None;
        self.reset_scheduler();
        let generation = self.current_generation;
        self.disarmed_generation = Some(generation);
        self.ineligible_generation = Some(generation);
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.source_generation == generation)
        {
            self.disarm_active();
        }
    }

    /// Stop the running download without a word to the viewer. A Save that waits for it
    /// keeps it.
    fn disarm_active(&mut self) {
        if self.hand_over_active() {
            return;
        }
        if let Some(active) = self.active.as_mut() {
            active.disarmed = true;
            active.control.cancel();
        }
    }

    /// Join the running download of this page and selection from an explicit Save, instead
    /// of a second download of the same video. `None` when there is nothing to join: no
    /// download, one of another address or selection, one that is being stopped, one that
    /// was given the viewer's cookies, which a Save never uses, or a private session.
    pub fn share_download(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<SharedReplayDownload> {
        if self.private_session || !self.enabled {
            return None;
        }
        let active = self.active.as_mut().filter(|active| {
            active.url == source_url
                && active.format_selector.as_deref() == format_selector
                && !active.disarmed
                && !active.yielded
                && !active.with_cookies
                && !active.cancelled_by_user
                && !active.control.is_cancelled()
                && !active.is_shared()
        })?;
        let (shared, seat) = SharedReplayDownload::join();
        active.share = Some(seat);
        Some(shared)
    }

    /// Leave the running download to the Save that waits for it. False when none does, or
    /// when its destination is still open: that one downloads by itself later.
    fn hand_over_active(&mut self) -> bool {
        let Some(mut active) = self.active.take_if(|active| active.is_shared_for_good()) else {
            if let Some(active) = self.active.as_mut() {
                active.share = None;
            }
            return false;
        };
        // The worker goes on writing to the queues it was started with. They go along, so
        // that neither side drains what is meant for the other.
        let events = std::mem::take(&mut self.events);
        self.completed_meta = Arc::default();
        if let Some(seat) = active.share.take() {
            seat.hand_over(HandedDownload {
                job_id: active.job_id,
                control: active.control,
                events,
                worker: active.worker,
                staging: Some(active.staging),
            });
        }
        self.status = self.resting_status();
        true
    }

    fn reset_scheduler(&mut self) {
        self.scheduler.reset();
        self.eof_observed_generation = None;
        self.resumable_wake_at = None;
        self.scheduler_abandoned = false;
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
        // The viewer opened a page: a cancel of theirs has done its work.
        self.cancelled_by_viewer = None;
        self.offer(url, source_generation, format_selector);
    }

    /// [`Self::offer_stream`] for an open the player made by itself to go on with the
    /// page that was playing: a partial copy ran out, a stream failed. A download of
    /// that page the viewer cancelled is not started again by it.
    pub fn offer_continued_stream(
        &mut self,
        url: String,
        source_generation: u64,
        format_selector: Option<String>,
    ) {
        let cancelled = self
            .cancelled_by_viewer
            .as_ref()
            .is_some_and(|(key, selector)| {
                *key == replay_source_key(&url) && *selector == format_selector
            });
        if cancelled {
            self.current_generation = source_generation;
            self.candidate = None;
            self.resumable = None;
            self.ready_for_handoff = None;
            self.reset_scheduler();
            return;
        }
        self.offer(url, source_generation, format_selector);
    }

    fn offer(&mut self, url: String, source_generation: u64, format_selector: Option<String>) {
        self.current_generation = source_generation;
        self.candidate = None;
        self.ineligible_generation = None;
        self.ready_for_handoff = None;
        if self.disarmed_generation == Some(source_generation) {
            self.resumable = None;
            self.ineligible_generation = Some(source_generation);
            return;
        }
        if self.private_session {
            self.resumable = None;
            self.status = InternalStatus::Private;
            return;
        }
        if !self.enabled {
            self.resumable = None;
            self.status = InternalStatus::Disabled;
            return;
        }
        if self.yt_dlp.is_none() {
            self.resumable = None;
            self.status = InternalStatus::ToolUnavailable;
            return;
        }
        if self.active.is_none() {
            self.status = InternalStatus::Idle;
        }
        if !is_public_http_url(&url) {
            self.resumable = None;
            self.ineligible_generation = Some(source_generation);
            return;
        }
        if self.is_rejected(&url, format_selector.as_deref()) {
            self.resumable = None;
            self.reset_scheduler();
            return;
        }
        let source_key = replay_source_key(&url);
        if let Some(active) = self.active.as_mut()
            && !active.disarmed
            && active.source_key == source_key
            && active.format_selector == format_selector
        {
            active.url = url;
            active.source_generation = source_generation;
            return;
        }
        if let Some(resumable) = self.resumable.as_mut()
            && resumable.source_key == source_key
            && resumable.format_selector == format_selector
        {
            resumable.url = url;
            resumable.source_generation = source_generation;
            return;
        }
        self.resumable = None;
        self.reset_scheduler();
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
        if self.is_rejected(source_url, format_selector) {
            return None;
        }
        let verified = self.acquire_verified_for_source(source_url, format_selector)?;
        self.acquired = Some((source_url.to_owned(), format_selector.map(str::to_owned)));
        Some(verified.acquired)
    }

    fn acquire_verified_for_source(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<VerifiedReplay> {
        // Filed under the page's own address ([`replay_source_key`]); a copy
        // saved before that, under the exact URL opened, still counts.
        let key = replay_source_key(source_url);
        match self.acquire_verified_exact(&key, format_selector) {
            Some(replay) => Some(replay),
            None if key != source_url => self.acquire_verified_exact(source_url, format_selector),
            None => None,
        }
    }

    fn acquire_verified_exact(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<VerifiedReplay> {
        if self.private_session {
            return None;
        }
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            return None;
        }
        let cache = self.open_cache()?.clone();
        let candidate = match cache.pin_for_verification(source_url, format_selector) {
            Ok(Some(candidate)) => candidate,
            Ok(None) => return None,
            Err(error) => {
                eprintln!("Failed to read replay cache: {error}");
                self.status = InternalStatus::Error(
                    "Replay cache could not be read — streaming instead".to_owned(),
                );
                return None;
            }
        };
        let cancel = AtomicBool::new(false);
        match verify_pinned_candidate(&candidate, &cancel) {
            ReplayIntegrityVerdict::Verified => {
                match cache.confirm_verified(candidate, unix_now_i64()) {
                    Ok(verified) => Some(verified),
                    Err(error) => {
                        eprintln!("Failed to confirm verified replay: {error}");
                        None
                    }
                }
            }
            ReplayIntegrityVerdict::CorruptOrInvalid(reason) => {
                eprintln!("Invalidating corrupt cached replay: {reason}");
                let _ = cache.invalidate_corrupt_candidate(candidate);
                None
            }
            ReplayIntegrityVerdict::Cancelled => {
                drop(candidate);
                None
            }
            ReplayIntegrityVerdict::TransientIo(error) => {
                eprintln!("Failed to read replay cache: {error}");
                drop(candidate);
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
    ///
    /// The caller is the window's own thread, and a long video is gigabytes: only the
    /// file's size, time and identity are compared here. A worker reads the contents
    /// while the copy plays; [`Self::take_damaged_open`] tells when they are not what
    /// was saved.
    pub fn open_replay(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<AcquiredReplay> {
        let playing = self.pin_replay_for_open(source_url, format_selector)?;
        let checked = self.pin_replay_for_open(source_url, format_selector)?;
        self.note_acquired(source_url, format_selector.map(str::to_owned));
        self.check_open(checked);
        Some(playing.into_verified().acquired)
    }

    fn check_open(&mut self, candidate: PinnedReplayCandidate) {
        let path = candidate.path.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let (sender, verdict) = mpsc::channel();
        let notify = Arc::clone(&self.notify);
        let worker = thread::Builder::new()
            .name("okp-replay-check".to_owned())
            .spawn(move || {
                let verdict = verify_pinned_candidate(&candidate, &stop);
                let _ = sender.send((candidate, verdict));
                notify();
            });
        // Replacing the check before it stops its worker.
        self.open_check = match worker {
            Ok(_) => Some(OpenCheck {
                path,
                cancelled,
                verdict,
            }),
            Err(error) => {
                eprintln!("Failed to check the saved copy: {error}");
                None
            }
        };
    }

    /// The path of the copy [`Self::open_replay`] handed out last, once, when its contents
    /// turned out damaged. It is not offered again; if it still plays, the caller goes on
    /// from the URL.
    pub fn take_damaged_open(&mut self) -> Option<PathBuf> {
        let (candidate, verdict) = match self.open_check.as_ref()?.verdict.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.open_check = None;
                return None;
            }
        };
        let path = self.open_check.take()?.path.clone();
        match verdict {
            ReplayIntegrityVerdict::Verified => {
                let _ = self.confirm_pinned(candidate);
                None
            }
            ReplayIntegrityVerdict::CorruptOrInvalid(reason) => {
                eprintln!("Invalidating corrupt cached replay: {reason}");
                if let Some(cache) = self.cache.as_ref()
                    && let Err(error) = cache.invalidate_corrupt_candidate(candidate)
                {
                    eprintln!("Failed to invalidate replay cache entry: {error}");
                }
                Some(path)
            }
            ReplayIntegrityVerdict::TransientIo(error) => {
                eprintln!("Failed to read replay cache: {error}");
                None
            }
            ReplayIntegrityVerdict::Cancelled => None,
        }
    }

    /// Acquire an O(1) pinned replay candidate for `open_replay` without reading
    /// or hashing file contents under lock.
    pub(crate) fn pin_replay_for_open(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<PinnedReplayCandidate> {
        self.pin_candidate_for_handoff(source_url, format_selector)
    }

    /// Acquire an O(1) pinned replay candidate for handoff verification without
    /// reading or hashing file contents under lock.
    pub(crate) fn pin_candidate_for_handoff(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<PinnedReplayCandidate> {
        match self.pin_unrejected_candidate(source_url, format_selector) {
            PinLookup::Hit(candidate) => Some(*candidate),
            PinLookup::TemporarilyRejected | PinLookup::Miss => None,
        }
    }

    fn pin_unrejected_candidate(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> PinLookup {
        if self.private_session || !self.enabled || self.is_rejected(source_url, format_selector) {
            return PinLookup::Miss;
        }
        if self.cache.is_none() && self.root.as_ref().is_none_or(|root| !root.is_dir()) {
            return PinLookup::Miss;
        }
        let Some(cache) = self.open_cache().cloned() else {
            return PinLookup::Miss;
        };
        let key = replay_source_key(source_url);
        let pin_exact = |target: &str| match cache.pin_for_verification(target, format_selector) {
            Ok(candidate) => candidate,
            Err(error) => {
                eprintln!("Failed to pin replay cache entry: {error}");
                None
            }
        };
        let Some(candidate) = pin_exact(&key)
            .or_else(|| (key != source_url).then(|| pin_exact(source_url)).flatten())
        else {
            return PinLookup::Miss;
        };
        let version = candidate.version();
        if self
            .temporarily_rejected_versions
            .iter()
            .any(|(rej_key, rej_fmt, rej_ver)| {
                *rej_key == key && rej_fmt.as_deref() == format_selector && *rej_ver == version
            })
        {
            drop(candidate);
            return PinLookup::TemporarilyRejected;
        }
        PinLookup::Hit(Box::new(candidate))
    }

    /// The cache a pinned candidate came from, or `None` while none was opened.
    pub(crate) fn opened(&self) -> Option<&ReplayCache> {
        self.cache.as_ref()
    }

    pub(crate) fn confirm_pinned(
        &self,
        candidate: PinnedReplayCandidate,
    ) -> Option<VerifiedReplay> {
        let cache = self.cache.as_ref()?;
        match cache.confirm_verified(candidate, unix_now_i64()) {
            Ok(verified) => Some(verified),
            Err(error) => {
                eprintln!("Failed to confirm verified replay: {error}");
                None
            }
        }
    }

    pub(crate) fn note_acquired(&mut self, source_url: &str, format_selector: Option<String>) {
        self.acquired = Some((source_url.to_owned(), format_selector));
    }

    pub(crate) fn mark_rejected(
        &mut self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> bool {
        self.rejected.insert((
            replay_source_key(source_url),
            format_selector.map(str::to_owned),
        ))
    }

    fn is_rejected(&self, source_url: &str, format_selector: Option<&str>) -> bool {
        self.rejected.contains(&(
            replay_source_key(source_url),
            format_selector.map(str::to_owned),
        ))
    }

    fn clear_matching_state(&mut self, canonical_key: &str, format_selector: Option<&str>) {
        if self.acquired.as_ref().is_some_and(|(url, sel)| {
            replay_source_key(url) == canonical_key && sel.as_deref() == format_selector
        }) {
            self.acquired = None;
        }
        if self.ready_for_handoff.as_ref().is_some_and(|ready| {
            replay_source_key(&ready.url) == canonical_key
                && ready.format_selector.as_deref() == format_selector
        }) {
            self.ready_for_handoff = None;
        }
        if self.resumable.as_ref().is_some_and(|resumable| {
            resumable.source_key == canonical_key
                && resumable.format_selector.as_deref() == format_selector
        }) {
            self.resumable = None;
            self.reset_scheduler();
        }
        if self.candidate.as_ref().is_some_and(|cand| {
            replay_source_key(&cand.url) == canonical_key
                && cand.format_selector.as_deref() == format_selector
        }) {
            self.candidate = None;
        }
        if let Some(active) = self.active.as_ref()
            && !active.disarmed
            && active.source_key == canonical_key
            && active.format_selector.as_deref() == format_selector
        {
            self.disarm_active();
        }
        self.temporarily_rejected_versions
            .retain(|(rej_key, rej_fmt, _)| {
                !(rej_key == canonical_key && rej_fmt.as_deref() == format_selector)
            });
    }

    pub(crate) fn quarantine_rejected_candidate(
        &mut self,
        candidate: PinnedReplayCandidate,
        permanently_unusable: bool,
        reason: &str,
    ) -> bool {
        let key = if candidate.canonical_source_key.trim().is_empty() {
            replay_source_key(&candidate.entry_key)
        } else {
            replay_source_key(&candidate.canonical_source_key)
        };
        let entry_key = candidate.entry_key.clone();
        let format_selector = candidate.format_selector.clone();
        let version = candidate.version();
        drop(candidate);

        if !permanently_unusable {
            let tuple = (key.clone(), format_selector.clone(), version);
            if !self
                .temporarily_rejected_versions
                .iter()
                .any(|existing| existing == &tuple)
            {
                self.temporarily_rejected_versions.push(tuple);
            }
            if self.ready_for_handoff.as_ref().is_some_and(|ready| {
                replay_source_key(&ready.url) == key && ready.format_selector == format_selector
            }) {
                self.ready_for_handoff = None;
            }
            if self.candidate.as_ref().is_some_and(|cand| {
                replay_source_key(&cand.url) == key && cand.format_selector == format_selector
            }) {
                self.candidate = None;
            }
            return true;
        }

        self.mark_rejected(&key, format_selector.as_deref());
        self.clear_matching_state(&key, format_selector.as_deref());

        let mut quarantined = false;
        if !self.private_session
            && (self.cache.is_some() || self.root.as_ref().is_some_and(|root| root.is_dir()))
            && let Some(cache) = self.open_cache().cloned()
        {
            match cache.quarantine_versioned(
                &key,
                format_selector.as_deref(),
                version,
                true,
                reason,
            ) {
                Ok(()) => quarantined = true,
                Err(error) => {
                    eprintln!("Failed to quarantine replay cache entry: {error}");
                }
            }
            if entry_key != key {
                let _ = cache.quarantine_versioned(
                    &entry_key,
                    format_selector.as_deref(),
                    version,
                    true,
                    reason,
                );
            }
        }
        if self.active.is_none() {
            self.status = self.resting_status();
        }
        self.last_notice = Some("Cached replay unavailable — streaming instead".to_owned());
        quarantined
    }

    /// Whether a saved copy of `url` would play instead of a fresh resolve.
    pub fn can_replay(&mut self, url: &str, format_selector: Option<&str>) -> bool {
        self.enabled
            && !self.private_session
            && !self.is_rejected(url, format_selector)
            && self.open_cache().is_some()
            && self.has_cached_entry(url, format_selector)
    }

    /// Invalidate a cached entry that failed playback so fallback streams fresh, and stop
    /// re-caching the refused selection for the rest of the session.
    pub fn invalidate(&mut self, source_url: &str) {
        self.open_check = None;
        let key = replay_source_key(source_url);
        let selector = self
            .acquired
            .take()
            .filter(|(url, _)| replay_source_key(url) == key)
            .and_then(|(_, selector)| selector);
        self.mark_rejected(&key, selector.as_deref());
        self.clear_matching_state(&key, selector.as_deref());
        if !self.private_session
            && (self.cache.is_some() || self.root.as_ref().is_some_and(|root| root.is_dir()))
            && let Some(cache) = self.open_cache().cloned()
        {
            let pinned = cache
                .pin_for_verification(&key, selector.as_deref())
                .ok()
                .flatten()
                .or_else(|| {
                    (key != source_url)
                        .then(|| {
                            cache
                                .pin_for_verification(source_url, selector.as_deref())
                                .ok()
                                .flatten()
                        })
                        .flatten()
                });
            if let Some(cand) = pinned {
                let version = cand.version();
                let entry_key = cand.entry_key.clone();
                drop(cand);
                if let Err(error) = cache.quarantine_versioned(
                    &key,
                    selector.as_deref(),
                    version,
                    true,
                    "invalidated",
                ) {
                    eprintln!("Failed to quarantine replay cache entry: {error}");
                }
                if entry_key != key {
                    let _ = cache.quarantine_versioned(
                        &entry_key,
                        selector.as_deref(),
                        version,
                        true,
                        "invalidated",
                    );
                }
            } else {
                for filed in [key.as_str(), source_url] {
                    if let Err(error) = cache.invalidate(filed) {
                        eprintln!("Failed to invalidate replay cache entry: {error}");
                    }
                    if key == source_url {
                        break;
                    }
                }
            }
        }
        if self.active.is_none() {
            self.status = self.resting_status();
        }
        self.last_notice = Some("Cached replay unavailable — streaming instead".to_owned());
    }

    /// Relinquish bandwidth without waiting for the worker on the session
    /// thread. A user's explicit cancel retains its normal notification. A download that
    /// an explicit Save with a destination waits for goes on, as one of its own would.
    pub(crate) fn yield_to_playback(&mut self) -> bool {
        if let Some(active) = self.active.as_mut()
            && !active.is_shared_for_good()
            && active.control.yield_network()
        {
            active.share = None;
            active.yielded = true;
            return true;
        }
        false
    }

    pub(crate) fn take_ready_handoff(&mut self) -> Option<ReadyReplayHandoff> {
        self.ready_for_handoff.take()
    }

    #[cfg(test)]
    pub(crate) fn acquire_verified_for_handoff(
        &mut self,
        url: &str,
        format_selector: Option<&str>,
    ) -> Option<VerifiedReplay> {
        if self.private_session || !self.enabled || self.is_rejected(url, format_selector) {
            return None;
        }
        let verified = self.acquire_verified_for_source(url, format_selector)?;
        self.acquired = Some((url.to_owned(), format_selector.map(str::to_owned)));
        Some(verified)
    }

    #[cfg(test)]
    pub(crate) fn is_current_resumable_or_active(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.source_generation == self.current_generation && !a.disarmed)
            || self
                .resumable
                .as_ref()
                .is_some_and(|r| r.source_generation == self.current_generation)
    }

    pub(crate) fn next_scheduler_wake(
        &self,
        playing: bool,
        last_seek_at: Option<Instant>,
        now: Instant,
    ) -> Option<Instant> {
        if !self.enabled
            || self.private_session
            || self.disarmed_generation == Some(self.current_generation)
        {
            return None;
        }
        if let Some(ready) = self.ready_for_handoff.as_ref()
            && ready.source_generation == self.current_generation
        {
            if playing {
                return Some(now + Duration::from_millis(200));
            }
            if let Some(seek_at) = last_seek_at {
                let seek_settle = seek_at + Duration::from_millis(500);
                if seek_settle > now {
                    return Some(seek_settle);
                }
            }
            return None;
        }
        if !playing || self.scheduler_abandoned {
            return None;
        }
        if let Some(resumable) = self.resumable.as_ref()
            && resumable.source_generation == self.current_generation
        {
            let mut wake_at = self.resumable_wake_at;
            if let Some(seek_at) = last_seek_at {
                let seek_settle = seek_at + self.scheduler.config().seek_quiet_for_start;
                if seek_settle > now {
                    wake_at = Some(wake_at.map_or(seek_settle, |w| w.max(seek_settle)));
                }
            }
            return Some(
                wake_at
                    .filter(|&w| w > now)
                    .unwrap_or_else(|| now + Duration::from_millis(200)),
            );
        }
        if self.candidate.as_ref().is_some_and(|c| {
            c.source_generation == self.current_generation && self.active.is_none()
        }) && let Some(seek_at) = last_seek_at
        {
            let seek_settle = seek_at + self.scheduler.config().seek_quiet_for_start;
            if seek_settle > now {
                return Some(seek_settle);
            }
        }
        None
    }

    /// [`Self::cancel_active`] on the viewer's word. Their cancel holds while the
    /// player goes on with the same page by itself; see
    /// [`Self::offer_continued_stream`].
    pub fn cancel_by_viewer(&mut self) -> bool {
        let stopped = self
            .active
            .as_ref()
            .filter(|active| !active.disarmed)
            .map(|active| (active.source_key.clone(), active.format_selector.clone()))
            .or_else(|| {
                self.resumable.as_ref().map(|resumable| {
                    (
                        resumable.source_key.clone(),
                        resumable.format_selector.clone(),
                    )
                })
            });
        if stopped.is_some() {
            self.cancelled_by_viewer = stopped;
        }
        self.cancel_active()
    }

    /// Cancel an active background download, returning true if one was running. For a Save
    /// that waits for it the download goes on; the cache is done with it either way.
    pub fn cancel_active(&mut self) -> bool {
        self.resumable = None;
        self.ready_for_handoff = None;
        self.reset_scheduler();
        if self.hand_over_active() {
            self.last_notice = Some("Canceling replay download…".to_owned());
            self.cancel_to_report = true;
            return true;
        }
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        active.cancelled_by_user = true;
        let cancelled = active.control.cancel();
        if cancelled {
            self.last_notice = Some("Canceling replay download…".to_owned());
        }
        cancelled
    }

    /// Remove all unpinned owned replay files and abandoned partials without
    /// touching pinned active files, a download in progress, or non-owned files.
    pub fn clear(&mut self) -> Result<String, String> {
        self.clear_with(ReplayCache::clear_unpinned)
    }

    /// [`Self::clear`] when no film plays from the cache or is about to: background work
    /// that still holds a file does not keep it in the cache.
    pub(crate) fn clear_all(&mut self) -> Result<String, String> {
        self.clear_with(ReplayCache::clear_all)
    }

    fn clear_with(
        &mut self,
        clear: impl Fn(&ReplayCache) -> std::io::Result<ReplayCacheClear>,
    ) -> Result<String, String> {
        let had_resumable = self.resumable.take().is_some();
        self.ready_for_handoff = None;
        self.temporarily_rejected_versions.clear();
        self.reset_scheduler();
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
        let cleared = clear(cache).map_err(|error| error.to_string())?;
        let removed = cleared.removed + recovered + usize::from(had_resumable);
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
        let demand = PlaybackDemand {
            playing,
            buffering: false,
            waiting_for_playback: false,
            foreground_network_demand: false,
            cache_duration: playing.then(|| duration.map(|d| d.max(100.0))).flatten(),
            time_pos: playing.then_some(0.0),
            duration,
            since_last_seek: None,
            resolving: false,
            guest_start_held: false,
        };
        self.poll_with_demand(source_generation, current_url, &demand, is_live)
    }

    /// Drive download scheduling with live playback-demand signals and drain
    /// completed/yielded/failed worker events.
    pub(crate) fn poll_with_demand(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        demand: &PlaybackDemand,
        is_live: bool,
    ) -> PollOutcome {
        self.current_generation = source_generation;
        let before_status = self.status.clone();
        let before_active = self.active.is_some();
        let mut changed = false;

        if self.private_session || !self.enabled {
            self.candidate = None;
            self.resumable = None;
            self.ready_for_handoff = None;
            self.reset_scheduler();
            self.cancel_active();
            self.status = if self.private_session {
                InternalStatus::Private
            } else {
                InternalStatus::Disabled
            };
        } else if self.disarmed_generation == Some(source_generation) {
            self.candidate = None;
            self.resumable = None;
            self.ready_for_handoff = None;
            if self
                .active
                .as_ref()
                .is_some_and(|active| active.source_generation == source_generation)
            {
                self.disarm_active();
            }
        } else if is_live {
            if self.candidate.is_some()
                || self.resumable.is_some()
                || self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.source_generation == source_generation)
            {
                self.disarm_current();
                changed = true;
            }
        } else if self.try_start_with_demand(source_generation, current_url, demand, is_live) {
            changed = true;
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
                if self.private_session {
                    ReplayCacheSourceState::ExcludedPrivate
                } else if !self.enabled {
                    ReplayCacheSourceState::ExcludedDisabled
                } else if playing_cached {
                    ReplayCacheSourceState::PlayingCached
                } else if self.ineligible_generation == Some(current_generation) {
                    ReplayCacheSourceState::ExcludedIneligible
                } else if self.active.as_ref().is_some_and(|active| {
                    active.source_key == replay_source_key(url) && !active.disarmed
                }) || self.resumable.as_ref().is_some_and(|resumable| {
                    resumable.source_generation == current_generation
                        && resumable.source_key == replay_source_key(url)
                }) {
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

    /// Cancel any active download, wait for the worker thread, and clean up staging. One
    /// that a Save waits for ends with that Save.
    pub fn shutdown(&mut self) {
        self.open_check = None;
        self.candidate = None;
        self.resumable = None;
        self.ready_for_handoff = None;
        self.reset_scheduler();
        self.hand_over_active();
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
        !self.is_rejected(url, format_selector) && self.cached_path(url, format_selector).is_some()
    }

    /// A non-pinning, read-only lookup for chapter decoders. It never starts a
    /// download. A subsequent Clear may remove the file before decoding.
    pub fn preview_path(&self, url: &str, format_selector: Option<&str>) -> Option<PathBuf> {
        if self.private_session || !self.enabled || self.is_rejected(url, format_selector) {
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

    #[cfg(test)]
    fn try_start(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        duration: Option<f64>,
        playing: bool,
        is_live: bool,
    ) -> bool {
        let demand = PlaybackDemand {
            playing,
            buffering: false,
            waiting_for_playback: false,
            foreground_network_demand: false,
            cache_duration: playing.then(|| duration.map(|d| d.max(100.0))).flatten(),
            time_pos: playing.then_some(0.0),
            duration,
            since_last_seek: None,
            resolving: false,
            guest_start_held: false,
        };
        self.try_start_with_demand(source_generation, current_url, &demand, is_live)
    }

    fn try_start_with_demand(
        &mut self,
        source_generation: u64,
        current_url: Option<&str>,
        demand: &PlaybackDemand,
        is_live: bool,
    ) -> bool {
        let now = Instant::now();
        if self.eof_observed_generation != Some(source_generation) {
            self.scheduler.clear_eof_buffered();
            self.eof_observed_generation = Some(source_generation);
        }
        self.scheduler.observe_demand(demand);
        if let Some(active) = self.active.as_ref() {
            if !active.yielded
                && !active.disarmed
                && self.scheduler.decide(demand, true, false, now) == ScheduleAction::YieldActive
            {
                return self.yield_to_playback();
            }
            return false;
        }
        if is_live {
            if self.candidate.is_some() || self.resumable.is_some() {
                self.candidate = None;
                self.resumable = None;
                self.ineligible_generation = Some(source_generation);
                return true;
            }
            return false;
        }

        if let Some(resumable) = self.resumable.as_ref() {
            let url_matches =
                current_url.is_some_and(|u| replay_source_key(u) == resumable.source_key);
            if !url_matches
                || (!demand.resolving && resumable.source_generation != source_generation)
            {
                self.resumable = None;
                self.reset_scheduler();
            } else if resumable.source_generation != source_generation {
                return false;
            }
        }

        if self.resumable.is_none() {
            let Some(candidate) = self.candidate.clone() else {
                return false;
            };
            if candidate.source_generation != source_generation
                || current_url != Some(candidate.url.as_str())
            {
                self.candidate = None;
                return false;
            }
            if self.yt_dlp.is_none() {
                self.candidate = None;
                self.status = InternalStatus::ToolUnavailable;
                return true;
            }
            if demand.playing {
                match self
                    .pin_unrejected_candidate(&candidate.url, candidate.format_selector.as_deref())
                {
                    PinLookup::Hit(pinned) => {
                        let container_verified = pinned
                            .metadata
                            .as_ref()
                            .is_some_and(|meta| meta.container_verified);
                        let metadata = pinned.metadata.clone();
                        drop(pinned);
                        self.candidate = None;
                        self.status = InternalStatus::Ready;
                        if container_verified {
                            self.ready_for_handoff = Some(ReadyReplayHandoff {
                                url: candidate.url,
                                source_generation,
                                format_selector: candidate.format_selector,
                                metadata,
                            });
                        }
                        return true;
                    }
                    PinLookup::TemporarilyRejected => {
                        self.candidate = None;
                        return false;
                    }
                    PinLookup::Miss => {}
                }
            }
        }

        let has_resumable = self.resumable.is_some();
        match self.scheduler.decide(demand, false, has_resumable, now) {
            ScheduleAction::Wait | ScheduleAction::YieldActive => false,
            ScheduleAction::Abandon => {
                self.candidate = None;
                self.resumable_wake_at = None;
                self.scheduler_abandoned = true;
                self.resumable.take().is_some()
            }
            ScheduleAction::StartFresh => {
                if demand.duration.is_none_or(|d| !d.is_finite() || d <= 0.0) {
                    return false;
                }
                let Some(candidate) = self.candidate.clone() else {
                    return false;
                };
                self.start_fresh_download(candidate)
            }
            ScheduleAction::ResumePartial => {
                if demand.duration.is_none_or(|d| !d.is_finite() || d <= 0.0) {
                    return false;
                }
                let Some(resumable) = self.resumable.take() else {
                    return false;
                };
                self.resume_partial_download(resumable)
            }
        }
    }

    fn start_fresh_download(&mut self, candidate: StreamCandidate) -> bool {
        let Some(executable) = self.yt_dlp.clone() else {
            self.candidate = None;
            self.status = InternalStatus::ToolUnavailable;
            return true;
        };

        self.staging_sequence = self.staging_sequence.wrapping_add(1).max(1);
        let staging_id = DownloadJobId(self.staging_sequence);
        let Some(cache) = self.open_cache() else {
            self.candidate = None;
            return true;
        };
        let source_key = replay_source_key(&candidate.url);
        let staging = match cache.begin_download_for_format(
            &source_key,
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

        let started = self.spawn_download_worker(
            candidate.url,
            source_key,
            candidate.source_generation,
            candidate.format_selector,
            staging,
            None,
            executable,
        );
        self.candidate = None;
        if started {
            self.scheduler.record_started();
            self.resumable_wake_at = None;
        }
        true
    }

    fn resume_partial_download(&mut self, resumable: ResumableReplayDownload) -> bool {
        let Some(executable) = self.yt_dlp.clone() else {
            drop(resumable);
            self.status = InternalStatus::ToolUnavailable;
            return true;
        };
        let started = self.spawn_download_worker(
            resumable.url,
            resumable.source_key,
            resumable.source_generation,
            resumable.format_selector,
            resumable.staging,
            resumable.cached_probe,
            executable,
        );
        if started {
            self.scheduler.record_started();
            self.resumable_wake_at = None;
            okp_core::open_trace::mark("replay download resumed");
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_download_worker(
        &mut self,
        url: String,
        source_key: String,
        source_generation: u64,
        format_selector: Option<String>,
        staging: ReplayCacheStaging,
        cached_probe: Option<CachedReplayProbe>,
        executable: PathBuf,
    ) -> bool {
        let mut request = match MediaDownloadRequest::public_vod(
            url.clone(),
            staging.download_target(),
            DownloadPurpose::ReplayCache,
            DownloadContainer::Preserve,
            staging.max_bytes(),
        ) {
            Ok(request) => request,
            Err(error) => {
                self.abandon(staging);
                eprintln!("Replay download request was rejected: {error}");
                self.ineligible_generation = Some(source_generation);
                return false;
            }
        };
        request.format_selector = format_selector.clone();

        let job_id = DownloadJobId(self.next_job_id);
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        let control = Arc::new(DownloadControl::default());
        let worker_control = Arc::clone(&control);
        let cookie_args = if self.private_session {
            Vec::new()
        } else {
            self.youtube_cookie_args.clone()
        };
        let with_cookies = !cookie_args.is_empty();
        // A resumed download does not go on with cookies the viewer has changed or taken away
        // since: the page is asked again.
        let cached_probe = cached_probe.filter(|probe| !probe.needs_other_cookies(&cookie_args));
        let probe_slot = Arc::new(Mutex::new(cached_probe.clone()));
        let worker_probe_slot = Arc::clone(&probe_slot);
        let events = Arc::clone(&self.events);
        let completed_meta = Arc::clone(&self.completed_meta);
        let notify = Arc::clone(&self.notify);
        let js_runtime = self.js_runtime.clone();

        push_event(&events, &notify, MediaDownloadEvent::Started { job_id });

        let spawned = thread::Builder::new()
            .name(format!("okp-replay-dl-{}", job_id.0))
            .spawn(move || {
                let outcome = match run_yt_dlp_replay_download_with_cookies(
                    job_id,
                    &request,
                    &executable,
                    &js_runtime,
                    &cookie_args,
                    &worker_control,
                    &events,
                    &notify,
                    cached_probe.as_ref(),
                    &worker_probe_slot,
                ) {
                    Ok(completed) => {
                        let media = completed.media.clone();
                        completed_meta
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(job_id, completed);
                        MediaDownloadOutcome::Completed(media)
                    }
                    Err(outcome) => outcome,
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
                    url,
                    source_key,
                    source_generation,
                    format_selector,
                    staging,
                    control,
                    probe_slot,
                    worker: Some(worker),
                    yielded: false,
                    disarmed: false,
                    cancelled_by_user: false,
                    with_cookies,
                    share: None,
                });
                self.status = InternalStatus::Downloading { percent: None };
                true
            }
            Err(error) => {
                self.abandon(staging);
                self.status = InternalStatus::Error(format!(
                    "Could not start replay download worker: {error}"
                ));
                false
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
        if std::mem::take(&mut self.cancel_to_report) && allow_promotion {
            self.last_notice = Some("Replay download canceled".to_owned());
            notices.push("Replay download canceled".to_owned());
            changed = true;
        }
        for event in drained {
            match event {
                MediaDownloadEvent::Started { .. } => {}
                MediaDownloadEvent::Progress(progress)
                    if self.active.as_ref().map(|a| a.job_id) == Some(progress.job_id) =>
                {
                    if let Some(share) = self.active.as_ref().and_then(|a| a.share.as_ref()) {
                        share.progress(&progress);
                    }
                    let next = InternalStatus::Downloading {
                        percent: progress.percent(),
                    };
                    if self.status != next {
                        self.status = next;
                        changed = true;
                    }
                }
                MediaDownloadEvent::Progress(_) => {}
                MediaDownloadEvent::Terminal { job_id, outcome } => {
                    let completed_detail = self
                        .completed_meta
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&job_id);
                    if self.active.as_ref().map(|a| a.job_id) != Some(job_id) {
                        continue;
                    }
                    changed = true;
                    let mut active = self.active.take().expect("matching replay job");
                    if let Some(worker) = active.worker.take()
                        && worker.thread().id() != thread::current().id()
                    {
                        let _ = worker.join();
                    }
                    // Every way below either settles this or drops it, which sends the
                    // Save to a download of its own.
                    let share = active.share.take();
                    let disarmed = active.disarmed
                        || self.disarmed_generation == Some(active.source_generation);
                    match outcome {
                        MediaDownloadOutcome::Completed(media) => {
                            let cancelled = active.cancelled_by_user
                                || active.control.is_hard_cancelled()
                                || (!active.yielded && active.control.is_cancelled());
                            if !allow_promotion || disarmed || cancelled {
                                self.abandon(active.staging);
                                if cancelled && allow_promotion && !disarmed {
                                    self.status = self.resting_status();
                                    self.last_notice = Some("Replay download canceled".to_owned());
                                    notices.push("Replay download canceled".to_owned());
                                } else if disarmed || !allow_promotion {
                                    self.status = self.resting_status();
                                }
                                continue;
                            }
                            let (content_fingerprint, media_meta, companions) =
                                match completed_detail {
                                    Some(detail) => (
                                        detail.content_fingerprint,
                                        Some(detail.metadata),
                                        detail.companions,
                                    ),
                                    None => (None, None, None),
                                };
                            let container_verified =
                                media_meta.as_ref().is_some_and(|m| m.container_verified);
                            let completed = self.open_cache().map(|cache| {
                                cache.commit_with_metadata_and_companions(
                                    active.staging,
                                    media,
                                    unix_now_i64(),
                                    content_fingerprint,
                                    media_meta.clone(),
                                    companions,
                                )
                            });
                            match completed {
                                Some(Ok(_)) => {
                                    if let Some(share) = share.filter(CacheSeat::is_wanted) {
                                        self.settle_promoted(
                                            &share,
                                            &active.source_key,
                                            active.format_selector.as_deref(),
                                        );
                                    }
                                    self.status = InternalStatus::Ready;
                                    self.last_notice = Some("Replay ready for History".to_owned());
                                    notices.push("Replay ready for History".to_owned());
                                    if container_verified
                                        && active.source_generation == self.current_generation
                                    {
                                        self.ready_for_handoff = Some(ReadyReplayHandoff {
                                            url: active.url,
                                            source_generation: active.source_generation,
                                            format_selector: active.format_selector,
                                            metadata: media_meta,
                                        });
                                    }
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
                            let now = Instant::now();
                            if active.yielded
                                && !active.cancelled_by_user
                                && !active.control.is_hard_cancelled()
                                && !disarmed
                                && allow_promotion
                                && active.source_generation == self.current_generation
                                && self.scheduler.record_yielded(now)
                            {
                                let cached_probe = active
                                    .probe_slot
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .take();
                                self.resumable_wake_at =
                                    Some(now + self.scheduler.config().yield_cooldown);
                                self.resumable = Some(ResumableReplayDownload {
                                    url: active.url,
                                    source_key: active.source_key,
                                    source_generation: active.source_generation,
                                    format_selector: active.format_selector,
                                    staging: active.staging,
                                    cached_probe,
                                });
                                okp_core::open_trace::mark("replay download yielded");
                                self.status = InternalStatus::Idle;
                                self.last_notice = None;
                            } else {
                                if active.yielded
                                    && !disarmed
                                    && allow_promotion
                                    && active.source_generation == self.current_generation
                                {
                                    self.resumable_wake_at = None;
                                    self.scheduler_abandoned = true;
                                }
                                self.abandon(active.staging);
                                self.status = self.resting_status();
                                if disarmed || !allow_promotion {
                                    // Suppressed by isolation, disabled policy, or private session.
                                } else if active.yielded {
                                    self.last_notice =
                                        Some("Replay skipped to protect playback".into());
                                } else {
                                    self.last_notice = Some("Replay download canceled".to_owned());
                                    notices.push("Replay download canceled".to_owned());
                                }
                            }
                        }
                        MediaDownloadOutcome::Rejected(reason) => {
                            if let Some(share) = share {
                                share.settle(SharedOutcome::Rejected(reason));
                            }
                            self.abandon(active.staging);
                            self.status = InternalStatus::Idle;
                            self.ineligible_generation = Some(active.source_generation);
                            eprintln!("Replay download excluded: {reason}");
                        }
                        MediaDownloadOutcome::Failed { message } => {
                            // The cache may try again later. The Save does not wait for it:
                            // it downloads by itself, or fails now if that is certain to fail.
                            if let Some(share) = share {
                                share.settle(SharedOutcome::failed(message.clone()));
                            }
                            let now = Instant::now();
                            if !disarmed
                                && allow_promotion
                                && active.source_generation == self.current_generation
                                && !is_non_transient_failure(&message)
                                && self.scheduler.record_transient_failure(now)
                            {
                                let cached_probe = active
                                    .probe_slot
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .take();
                                self.resumable_wake_at =
                                    Some(now + self.scheduler.config().transient_retry_backoff);
                                self.resumable = Some(ResumableReplayDownload {
                                    url: active.url,
                                    source_key: active.source_key,
                                    source_generation: active.source_generation,
                                    format_selector: active.format_selector,
                                    staging: active.staging,
                                    cached_probe,
                                });
                                self.status = InternalStatus::Idle;
                            } else {
                                if !disarmed
                                    && allow_promotion
                                    && active.source_generation == self.current_generation
                                    && !is_non_transient_failure(&message)
                                {
                                    self.resumable_wake_at = None;
                                    self.scheduler_abandoned = true;
                                }
                                self.abandon(active.staging);
                                eprintln!("Replay download failed: {message}");
                                if disarmed {
                                    self.status = self.resting_status();
                                } else {
                                    let display = replay_failure_label(&message).to_owned();
                                    self.last_notice = Some(display.clone());
                                    self.status = InternalStatus::Error(display);
                                }
                            }
                        }
                    }
                }
            }
        }
        (changed, notices)
    }

    /// Give the Save the entry the finished download became, pinned so that neither
    /// eviction nor Clear takes it before it is exported.
    fn settle_promoted(&self, share: &CacheSeat, source_key: &str, format_selector: Option<&str>) {
        let pinned = self
            .cache
            .as_ref()
            .and_then(|cache| cache.pin_for_verification(source_key, format_selector).ok())
            .flatten();
        let media = pinned.as_ref().map(|pinned| DownloadedMedia {
            path: pinned.path.clone(),
            extension: pinned.extension.clone(),
            byte_len: pinned.bytes,
        });
        if let (Some(pinned), Some(media)) = (pinned, media) {
            share.settle(SharedOutcome::Completed {
                media,
                source: SharedSource::Pinned(Box::new(pinned)),
            });
        }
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

/// How close to the downloaded boundary a seek may land and still play from disk.
const PARTIAL_REPLAY_SEEK_LEAD_SECONDS: f64 = 2.0;
/// A boundary this close to the end of the video is the end of the video.
const PARTIAL_REPLAY_END_TOLERANCE_SECONDS: f64 = 1.0;

/// Where playback of a partial copy goes next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PartialReplayStep {
    /// The place is on disk: the engine keeps the files it has.
    Disk,
    /// The place is not in the opened copy: open the page again at this position. That
    /// open takes a copy that reaches the place by now, and the network otherwise.
    Reopen { at: f64 },
    /// The video itself ended.
    Finished,
}

/// How far a partial copy plays from disk, and the rule for leaving it.
///
/// The engine cannot be left to find the boundary on its own. With the video cut short
/// and the audio whole it goes on playing sound without a picture, and it reports no
/// end. So the boundary is given to it as its `end` option ([`Self::engine_end`]): it
/// then reports an ordinary end of file there, and for a seek past it, and
/// [`Self::ended`] turns that report into the position to continue from.
///
/// The boundary of an opened copy never moves. The engine reads the fragments of a file
/// when it opens it and does not see what the download appends afterwards: with the end
/// moved on, the picture still stops where the file ended at the open. What the
/// download added is played by opening the copy again at the boundary.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PartialReplayBoundary {
    covered_seconds: f64,
    duration_seconds: f64,
    complete: bool,
}

impl PartialReplayBoundary {
    #[must_use]
    pub fn new(copy: &PartialCopy) -> Self {
        Self {
            covered_seconds: copy.covered_seconds,
            duration_seconds: copy.duration_seconds,
            complete: copy.complete,
        }
    }

    /// The value of the engine's `end` option, or `None` when the whole video is on
    /// disk and playback needs no limit.
    #[must_use]
    pub fn engine_end(&self) -> Option<f64> {
        (!self.complete).then_some(self.covered_seconds)
    }

    /// The duration of the whole video: what the seek bar, chapters and History use.
    #[must_use]
    pub fn duration_seconds(&self) -> f64 {
        self.duration_seconds
    }

    /// A seek to `target` seconds, decided before the engine is asked.
    #[must_use]
    pub fn seek(&self, target: f64) -> PartialReplayStep {
        let target = if target.is_finite() {
            target.clamp(0.0, self.duration_seconds.max(0.0))
        } else {
            0.0
        };
        if self.complete || target + PARTIAL_REPLAY_SEEK_LEAD_SECONDS <= self.covered_seconds {
            PartialReplayStep::Disk
        } else {
            PartialReplayStep::Reopen { at: target }
        }
    }

    /// The engine reported the end of the file with playback last seen at
    /// `last_position`.
    #[must_use]
    pub fn ended(&self, last_position: Option<f64>) -> PartialReplayStep {
        if self.complete
            || self.covered_seconds + PARTIAL_REPLAY_END_TOLERANCE_SECONDS >= self.duration_seconds
        {
            return PartialReplayStep::Finished;
        }
        let at = last_position
            .filter(|position| position.is_finite() && *position >= 0.0)
            .map_or(self.covered_seconds, |position| {
                position.min(self.covered_seconds)
            });
        PartialReplayStep::Reopen { at }
    }
}

/// A copy that is still downloading, ready to play from disk in place of its page.
#[derive(Clone, Debug, PartialEq)]
pub struct PartialReplay {
    pub source_url: String,
    pub format_selector: Option<String>,
    /// The engine's main file.
    pub video: PathBuf,
    /// The engine's `audio-file`.
    pub audio: PathBuf,
    pub boundary: PartialReplayBoundary,
}

impl SessionReplayCache {
    /// The copy of `source_url` that is still downloading, when playback can start from
    /// disk at `start_seconds` without a request to the network. `None` sends the open
    /// to the network as before: a private session, the cache off, no download of this
    /// page and selection, or a copy the rule of
    /// [`ReplayCacheStaging::partial_copy`] refuses.
    ///
    /// Nothing here touches the download: it goes on. Asked again at the boundary of
    /// the copy it gave, this returns what the download has added since.
    #[must_use]
    pub fn open_partial_replay(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        start_seconds: f64,
    ) -> Option<PartialReplay> {
        self.open_partial_replay_with(
            source_url,
            format_selector,
            start_seconds,
            &PartialCopyRules::for_this_platform(),
        )
    }

    /// [`Self::open_partial_replay`] for the open that continues a partial copy at its
    /// boundary. That open is a reload the viewer sees, so it takes the disk only for a
    /// long stretch, or for the whole video; anything less continues from the network.
    #[must_use]
    pub fn continue_partial_replay(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        start_seconds: f64,
    ) -> Option<PartialReplay> {
        self.open_partial_replay_with(
            source_url,
            format_selector,
            start_seconds,
            &PartialCopyRules {
                min_lead_seconds: PARTIAL_COPY_CONTINUE_LEAD_SECONDS,
                lead_spans_two_fragments: true,
                ..PartialCopyRules::for_this_platform()
            },
        )
    }

    /// [`Self::open_partial_replay`] under other rules. The duration the page gave for
    /// the video is added to them when the download knows it.
    #[must_use]
    pub fn open_partial_replay_with(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
        start_seconds: f64,
        rules: &PartialCopyRules,
    ) -> Option<PartialReplay> {
        if self.private_session || !self.enabled || self.is_rejected(source_url, format_selector) {
            return None;
        }
        let (staging, page_duration) = self.downloading_staging(source_url, format_selector)?;
        let rules = PartialCopyRules {
            page_duration_seconds: rules.page_duration_seconds.or(page_duration),
            ..*rules
        };
        let copy = staging.partial_copy(start_seconds, &rules).ok()?;
        Some(PartialReplay {
            source_url: source_url.to_owned(),
            format_selector: format_selector.map(str::to_owned),
            boundary: PartialReplayBoundary::new(&copy),
            video: copy.video,
            audio: copy.audio,
        })
    }

    /// Whether a cancel of the viewer's still holds.
    #[cfg(test)]
    pub(crate) fn viewer_cancel_holds(&self) -> bool {
        self.cancelled_by_viewer.is_some()
    }

    /// The cancelled test download is gone, as after its worker reported.
    #[cfg(test)]
    pub(crate) fn finish_test_cancel(&mut self) {
        if let Some(active) = self.active.take() {
            assert!(active.cancelled_by_user);
            self.abandon(active.staging);
        }
        self.status = self.resting_status();
    }

    /// The test download finished: its copy of these bytes is in the cache.
    #[cfg(test)]
    pub(crate) fn complete_test_download(&mut self, media: &[u8]) -> PathBuf {
        let active = self.active.take().expect("a test download");
        let file = active
            .staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        std::fs::write(&file, media).expect("merged media");
        let media = okp_core::media_download::DownloadedMedia::new(file, media.len() as u64)
            .expect("downloaded media");
        self.status = InternalStatus::Ready;
        self.cache
            .as_ref()
            .expect("cache")
            .complete_download(active.staging, media, 1)
            .expect("commit")
            .path
    }

    /// Whether a Save has a place in the test download.
    #[cfg(test)]
    pub(crate) fn test_download_shared(&self) -> Option<bool> {
        self.active.as_ref().map(ActiveReplayDownload::is_shared)
    }

    /// Whether the running download was told to make way for playback.
    #[cfg(test)]
    pub(crate) fn test_download_yielded(&self) -> Option<bool> {
        self.active
            .as_ref()
            .map(|active| active.yielded || active.control.is_cancelled())
    }

    /// The staging directory of the download of this page and selection, running or
    /// set aside for playback, and the duration its probe of the page gave.
    fn downloading_staging(
        &self,
        source_url: &str,
        format_selector: Option<&str>,
    ) -> Option<(&ReplayCacheStaging, Option<f64>)> {
        let source_key = replay_source_key(source_url);
        if let Some(active) = self.active.as_ref()
            && !active.disarmed
            && !active.cancelled_by_user
            && active.source_key == source_key
            && active.format_selector.as_deref() == format_selector
        {
            let duration = active
                .probe_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .and_then(CachedReplayProbe::duration);
            return Some((&active.staging, duration));
        }
        self.resumable
            .as_ref()
            .filter(|resumable| {
                resumable.source_key == source_key
                    && resumable.format_selector.as_deref() == format_selector
            })
            .map(|resumable| {
                let duration = resumable
                    .cached_probe
                    .as_ref()
                    .and_then(CachedReplayProbe::duration);
                (&resumable.staging, duration)
            })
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
    } else if message == INCOMPLETE_MEDIA_MESSAGE {
        "Replay not saved: the downloaded media file was incomplete"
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

/// What the tests of partial copies share: a fragmented video and a download in progress.
#[cfg(test)]
pub(crate) mod partial_fixtures {
    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A fragmented video of four fragments, 1000 bytes and five seconds each, and the
    /// offset of its first fragment.
    pub(crate) fn fragmented_video() -> (Vec<u8>, usize) {
        fragmented_video_of(4)
    }

    /// The same with this many fragments.
    pub(crate) fn fragmented_video_of(fragments: u16) -> (Vec<u8>, usize) {
        let mut handler = vec![0; 8];
        handler.extend_from_slice(b"vide");
        handler.extend_from_slice(&[0; 13]);
        let movie = iso_box(
            b"moov",
            &iso_box(b"trak", &iso_box(b"mdia", &iso_box(b"hdlr", &handler))),
        );
        let mut index = vec![0; 4];
        index.extend_from_slice(&1_u32.to_be_bytes());
        index.extend_from_slice(&1000_u32.to_be_bytes());
        index.extend_from_slice(&[0; 10]);
        index.extend_from_slice(&fragments.to_be_bytes());
        for _ in 0..fragments {
            index.extend_from_slice(&1000_u32.to_be_bytes());
            index.extend_from_slice(&5000_u32.to_be_bytes());
            index.extend_from_slice(&0x9000_0000_u32.to_be_bytes());
        }
        let mut file = iso_box(b"ftyp", b"dash\0\0\0\0iso6");
        file.extend_from_slice(&movie);
        file.extend_from_slice(&iso_box(b"sidx", &index));
        let first_fragment = file.len();
        file.extend(std::iter::repeat_n(0xAB, 1000 * usize::from(fragments)));
        (file, first_fragment)
    }
}

#[cfg(test)]
impl SessionReplayCache {
    /// A download of `url` in progress, as the cache holds it, of a page that gave
    /// `duration` for its video. The stand-in downloader is the test, which writes
    /// into the returned staging directory.
    pub(crate) fn begin_test_download(
        &mut self,
        url: &str,
        selector: Option<&str>,
        duration: Option<f64>,
    ) -> PathBuf {
        let staging = self
            .open_cache()
            .expect("cache opens")
            .begin_download_for_format(url, DownloadJobId(9), selector)
            .expect("staging");
        let directory = staging.download_target().staging_directory;
        self.active = Some(ActiveReplayDownload {
            job_id: DownloadJobId(9),
            url: url.to_owned(),
            source_key: replay_source_key(url),
            source_generation: self.current_generation,
            format_selector: selector.map(str::to_owned),
            staging,
            control: Arc::new(DownloadControl::default()),
            probe_slot: Arc::new(Mutex::new(Some(CachedReplayProbe::of_duration(duration)))),
            worker: None,
            yielded: false,
            disarmed: false,
            cancelled_by_user: false,
            with_cookies: false,
            share: None,
        });
        directory
    }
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
            source_key: replay_source_key("https://example.com/previous"),
            source_generation: 1,
            format_selector: None,
            staging: previous,
            control: Arc::new(DownloadControl::default()),
            probe_slot: Arc::new(Mutex::new(None)),
            worker: None,
            yielded: false,
            disarmed: false,
            cancelled_by_user: false,
            with_cookies: false,
            share: None,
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
    fn previous_replay_download_can_outlast_the_next_clips_playback() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let clip_a = "https://example.com/clip-a.mp4";
        let clip_b = "https://example.com/clip-b.mp4";
        cache.set_capacity(6).unwrap();

        // The intentional cache miss is still saving A when playback moves to B.
        cache.offer_stream(clip_a.into(), 1, None);
        let path = cache
            .begin_test_download(clip_a, None, Some(6.0))
            .join("media.mp4");
        std::fs::write(&path, b"clip").unwrap();
        cache.source_changed();
        cache.offer_stream(clip_b.into(), 2, None);
        cache.poll(2, Some(clip_b), Some(6.0), true, false);
        assert_eq!(cache.active.as_ref().unwrap().url, clip_a);
        assert!(!cache.has_cached_entry(clip_b, None));

        // A finishes only after B stops playing. B never starts its own save.
        cache
            .events
            .lock()
            .unwrap()
            .push_back(MediaDownloadEvent::Terminal {
                job_id: DownloadJobId(9),
                outcome: MediaDownloadOutcome::Completed(
                    okp_core::media_download::DownloadedMedia::new(path, 4).unwrap(),
                ),
            });
        cache.poll(2, Some(clip_b), Some(6.0), false, false);
        assert!(cache.active.is_none());
        assert!(cache.has_cached_entry(clip_a, None));
        cache.poll(2, Some(clip_b), Some(6.0), false, false);
        assert!(cache.active.is_none());
        assert!(!cache.has_cached_entry(clip_b, None));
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
            let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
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

    /// The worker that reads an opened copy lets a sound one play on, and one of an earlier
    /// open says nothing about the next.
    #[test]
    fn a_sound_copy_stays_after_its_check() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        save_valid_youtube_wav(&mut cache, &replay_source_key(url), 1, "Tai4Dh1suDY");
        drop(cache.open_replay(url, None).expect("the first open"));
        let playing = cache.open_replay(url, None).expect("the second open");
        let deadline = Instant::now() + Duration::from_secs(60);
        while cache.open_check.is_some() {
            assert_eq!(cache.take_damaged_open(), None);
            assert!(Instant::now() < deadline, "the check never ended");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(playing.path.is_file());
        assert!(cache.open_replay(url, None).is_some());
    }

    /// A copy saved for one URL shape of a YouTube video plays for every other shape,
    /// and a copy filed under the exact URL before the key was normalised still plays.
    #[test]
    fn an_open_of_any_url_shape_of_a_saved_youtube_video_plays_the_copy() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        save_valid_youtube_wav(
            &mut cache,
            &replay_source_key("https://youtu.be/Tai4Dh1suDY?si=share"),
            1,
            "Tai4Dh1suDY",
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
        save_valid_youtube_wav(&mut cache, legacy, 2, "aaaaaaaaaaa");
        assert!(cache.open_replay(legacy, None).is_some());
        cache.invalidate(legacy);
        assert!(cache.open_replay(legacy, None).is_none(), "invalidated");
    }

    /// Clear leaves a download in progress alone, as on Linux.
    #[cfg(unix)]
    #[test]
    fn clear_keeps_a_running_download() {
        let root = tempfile::tempdir().expect("cache dir");
        let slow = root.path().join("slow-yt-dlp");
        okp_test_fixtures::write_executable(&slow, "#!/bin/sh\nsleep 600\n");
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
        let root = tempfile::TempDir::new().unwrap();
        let log = root.path().join("runs.txt");
        let fake = root.path().join("fake-yt-dlp");
        okp_test_fixtures::write_executable(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
                 echo 'ERROR: Private Fixture Title https://private.example.test/?sig=secret' >&2\n\
                 exit 1\n",
                log.display()
            ),
        );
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
            let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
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

    fn valid_1s_wav() -> Vec<u8> {
        let sample_rate: u32 = 8000;
        let channels: u16 = 1;
        let bits_per_sample: u16 = 16;
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_size = byte_rate;
        let riff_size = 36 + data_size;
        let mut out = Vec::with_capacity((44 + data_size) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_size.to_le_bytes());
        out.resize((44 + data_size) as usize, 0);
        out
    }

    fn save_valid_youtube_wav(
        cache: &mut SessionReplayCache,
        filed: &str,
        id: u64,
        video_id: &str,
    ) {
        let store = cache.open_cache().expect("cache opens");
        let staging = store.begin_download(filed, DownloadJobId(id)).unwrap();
        let file = staging
            .download_target()
            .staging_directory
            .join("media.wav");
        let wav = valid_1s_wav();
        std::fs::write(&file, &wav).unwrap();
        let fp = okp_core::replay_handoff::compute_content_fingerprint(&file).unwrap();
        let meta = CachedMediaMetadata {
            video_id: Some(video_id.to_owned()),
            duration_ms: Some(1_000),
            verified_duration_ms: Some(1_000),
            has_video: Some(false),
            has_audio: Some(true),
            container_verified: true,
            audio_tracks: vec![okp_core::replay_handoff::TrackDescriptor {
                id: 1,
                lang: Some("und".to_owned()),
                ..Default::default()
            }],
            availability: Some("public".to_owned()),
            ..CachedMediaMetadata::default()
        };
        store
            .complete_download_with_metadata(
                staging,
                okp_core::media_download::DownloadedMedia::new(file, wav.len() as u64).unwrap(),
                1,
                Some(fp),
                Some(meta),
            )
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn yield_preserves_resumable_partial_resumes_with_continue_and_sets_ready_handoff() {
        use okp_core::replay_handoff::SchedulerConfig;
        use std::time::Duration;

        let root = tempfile::tempdir().unwrap();
        let fake = root.path().join("fake-yt-dlp");
        let marker = root.path().join("first-part-written");
        let runs_log = root.path().join("runs.log");

        let wav_path = root.path().join("fixture.wav");
        std::fs::write(&wav_path, valid_1s_wav()).unwrap();

        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
echo "$*" >> '{runs_log}'
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":1.0,"availability":"public","acodec":"pcm_s16le","is_live":false}}'
    exit 0 ;;
esac
stage=''
prev=''
for arg in "$@"; do
  if [[ "$prev" == "--paths" ]]; then stage="$arg"; fi
  prev="$arg"
done
if [[ ! -f "$stage/media.wav.part" ]]; then
  printf 'partial-prefix' > "$stage/media.wav.part"
  touch '{marker}'
  trap '' TERM
  sleep 600
fi
# Second run sees existing .part, verifies --continue reuse, and produces final wav.
test -f "$stage/media.wav.part"
cp '{wav_path}' "$stage/media.wav"
rm -f "$stage/media.wav.part"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
"#,
            runs_log = runs_log.display(),
            marker = marker.display(),
            wav_path = wav_path.display(),
        );
        okp_test_fixtures::write_executable(&fake, script);

        let mut cache = cache_with(root.path(), Some(fake.to_str().unwrap()));
        cache.scheduler = ReplayDownloadScheduler::with_config(SchedulerConfig {
            yield_cooldown: Duration::from_millis(20),
            seek_quiet_for_start: Duration::from_millis(20),
            seek_quiet_for_yield: Duration::from_millis(500),
            ..SchedulerConfig::default()
        });

        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        cache.offer_stream(url.to_owned(), 1, None);
        let steady = PlaybackDemand {
            playing: true,
            cache_duration: Some(1.0),
            time_pos: Some(0.2),
            duration: Some(1.0),
            since_last_seek: Some(Duration::from_secs(5)),
            ..PlaybackDemand::default()
        };
        cache.poll_with_demand(1, Some(url), &steady, false);
        assert!(cache.is_downloading());

        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(marker.exists());

        // Trigger yield via foreground seek pressure.
        let seek_pressure = PlaybackDemand {
            since_last_seek: Some(Duration::from_millis(50)),
            ..steady.clone()
        };
        cache.poll_with_demand(1, Some(url), &seek_pressure, false);
        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        while cache.active.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            cache.poll_with_demand(1, Some(url), &seek_pressure, false);
        }
        assert!(
            cache.resumable.is_some(),
            "partial staging must be preserved"
        );
        assert!(cache.is_current_resumable_or_active());
        assert_eq!(cache.status_label(), "Ready for eligible public videos");

        // After cooldown, steady demand resumes partial download with --continue.
        std::thread::sleep(Duration::from_millis(40));
        cache.poll_with_demand(1, Some(url), &steady, false);
        assert!(cache.is_downloading());
        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        while cache.is_downloading() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            cache.poll_with_demand(1, Some(url), &steady, false);
        }
        let ready = cache
            .take_ready_handoff()
            .expect("verified container must arm ready_for_handoff");
        assert_eq!(ready.source_generation, 1);
        assert!(
            ready
                .metadata
                .as_ref()
                .is_some_and(|m| m.container_verified)
        );
        assert!(cache.acquire_verified_for_handoff(url, None).is_some());
        let logged = std::fs::read_to_string(&runs_log).unwrap();
        let probe_runs = logged
            .lines()
            .filter(|line| line.contains("--dump-single-json"))
            .count();
        assert_eq!(
            probe_runs, 1,
            "resumed download must reuse cached probe without re-probing: {logged}"
        );
        cache.shutdown();
    }

    #[test]
    fn next_scheduler_wake_avoids_spinning_when_paused_idle_or_abandoned() {
        let root = tempfile::tempdir().unwrap();
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let now = Instant::now();
        assert_eq!(cache.next_scheduler_wake(false, None, now), None);
        assert_eq!(cache.next_scheduler_wake(true, None, now), None);

        let url = "https://www.youtube.com/watch?v=wake0000001";
        cache.offer_stream(url.to_owned(), 1, None);
        cache.current_generation = 1;
        assert_eq!(cache.next_scheduler_wake(false, None, now), None);
        assert_eq!(cache.next_scheduler_wake(true, None, now), None);

        let staging = cache
            .open_cache()
            .unwrap()
            .begin_download(url, DownloadJobId(9))
            .unwrap();
        cache.resumable = Some(ResumableReplayDownload {
            url: url.to_owned(),
            source_key: replay_source_key(url),
            source_generation: 1,
            format_selector: None,
            staging,
            cached_probe: None,
        });
        cache.resumable_wake_at = Some(now + Duration::from_secs(4));
        assert_eq!(cache.next_scheduler_wake(false, None, now), None);
        assert_eq!(
            cache.next_scheduler_wake(true, None, now),
            Some(now + Duration::from_secs(4))
        );

        cache.scheduler_abandoned = true;
        assert_eq!(cache.next_scheduler_wake(true, None, now), None);
        cache.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn transient_failure_retries_bounded_and_cleans_staging_and_disarm_blocks_promotion() {
        use okp_core::replay_handoff::SchedulerConfig;
        use std::time::Duration;

        let root = tempfile::tempdir().unwrap();
        let fake = root.path().join("fake-yt-dlp");
        let runs_log = root.path().join("runs.log");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":20.0,"availability":"public","is_live":false}}'
    exit 0 ;;
esac
echo "dl" >> '{runs_log}'
stage=''
prev=''
for arg in "$@"; do
  if [[ "$prev" == "--paths" ]]; then stage="$arg"; fi
  prev="$arg"
done
printf 'part' >> "$stage/media.mp4.part"
exit 1
"#,
            runs_log = runs_log.display()
        );
        okp_test_fixtures::write_executable(&fake, script);

        let mut cache = cache_with(root.path(), Some(fake.to_str().unwrap()));
        cache.scheduler = ReplayDownloadScheduler::with_config(SchedulerConfig {
            transient_retry_backoff: Duration::from_millis(15),
            max_transient_retries: 2,
            ..SchedulerConfig::default()
        });

        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let steady = PlaybackDemand {
            playing: true,
            cache_duration: Some(12.0),
            time_pos: Some(2.0),
            duration: Some(20.0),
            since_last_seek: Some(Duration::from_secs(5)),
            ..PlaybackDemand::default()
        };
        cache.offer_stream(url.to_owned(), 1, None);
        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        loop {
            cache.poll_with_demand(1, Some(url), &steady, false);
            if matches!(cache.status, InternalStatus::Error(_)) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "did not exhaust retries"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let runs = std::fs::read_to_string(&runs_log).unwrap();
        assert_eq!(runs.lines().count(), 3, "1 initial + 2 retries: {runs}");
        assert_eq!(cache.read_only_stats().staged_bytes, 0);
        assert!(cache.resumable.is_none());

        // Disarm cancels and blocks any promotion for current generation.
        cache.offer_stream(url.to_owned(), 2, None);
        cache.disarm_generation(2);
        cache.poll_with_demand(2, Some(url), &steady, false);
        assert!(!cache.is_downloading());
        assert!(cache.take_ready_handoff().is_none());
        cache.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn v3_red_cancel_download_after_completed_enqueue_never_promotes() {
        use std::time::Duration;

        let root = tempfile::tempdir().unwrap();
        let fake = root.path().join("fake-yt-dlp");
        let seed_file = root.path().join("seed.wav");
        std::fs::write(&seed_file, valid_1s_wav()).unwrap();
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
case " $* " in
  *" --dump-single-json "*)
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","duration":1.0,"availability":"public","acodec":"pcm_s16le","is_live":false}}'
    exit 0 ;;
esac
stage=''
prev=''
for arg in "$@"; do
  if [[ "$prev" == "--paths" ]]; then stage="$arg"; fi
  prev="$arg"
done
cp '{seed}' "$stage/media.wav"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.wav"
printf 'OKP-META\tdQw4w9WgXcQ\t1.0\tNA\tnone\tpcm_s16le\tNA\tpublic\tfalse\tnot_live\tnone\n'
"#,
            seed = seed_file.display()
        );
        okp_test_fixtures::write_executable(&fake, script);

        let mut cache = cache_with(root.path(), Some(fake.to_str().unwrap()));
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let demand = PlaybackDemand {
            playing: true,
            cache_duration: Some(1.0),
            time_pos: Some(0.2),
            duration: Some(1.0),
            since_last_seek: Some(Duration::from_secs(5)),
            ..PlaybackDemand::default()
        };
        cache.offer_stream(url.to_owned(), 1, None);
        cache.poll_with_demand(1, Some(url), &demand, false);
        assert!(cache.active.is_some());

        // Wait until worker finishes and pushes Completed BEFORE session polls drain_events().
        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        while !cache
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|ev| matches!(ev, MediaDownloadEvent::Terminal { .. }))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "worker did not enqueue Terminal"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            cache.events.lock().unwrap().iter().any(|ev| matches!(
                ev,
                MediaDownloadEvent::Terminal {
                    outcome: MediaDownloadOutcome::Completed(_),
                    ..
                }
            )),
            "worker must have genuinely enqueued Completed before CancelDownload"
        );

        // User explicitly cancels download BEFORE drain_events runs!
        assert!(cache.cancel_active());
        cache.poll_with_demand(1, Some(url), &demand, false);
        assert_eq!(
            cache.read_only_stats().entry_count,
            0,
            "completed event enqueued before confirmed CancelDownload must NOT promote"
        );
        assert!(cache.take_ready_handoff().is_none());
        cache.shutdown();
    }

    #[test]
    fn view_prefers_private_and_disabled_over_playing_cached() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let source = PlaylistItem::Url("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned());

        let normal = cache.view(Some(&source), 1, true, None);
        assert_eq!(
            normal.active_source_state,
            ReplayCacheSourceState::PlayingCached
        );

        cache.set_enabled(false);
        let disabled = cache.view(Some(&source), 1, true, None);
        assert_eq!(
            disabled.active_source_state,
            ReplayCacheSourceState::ExcludedDisabled
        );

        cache.set_private(true);
        let private = cache.view(Some(&source), 1, true, None);
        assert_eq!(
            private.active_source_state,
            ReplayCacheSourceState::ExcludedPrivate
        );
    }

    #[test]
    fn rejected_selection_is_canonicalized_across_youtube_aliases() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let watch = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let alias = "https://youtu.be/Tai4Dh1suDY?si=share";
        let shorts = "https://www.youtube.com/shorts/Tai4Dh1suDY";
        save_valid_youtube_wav(&mut cache, &replay_source_key(watch), 1, "Tai4Dh1suDY");
        assert!(cache.can_replay(alias, None));
        assert!(cache.preview_path(shorts, None).is_some());
        assert!(cache.pin_replay_for_open(alias, None).is_some());

        assert!(cache.mark_rejected(watch, None));
        assert!(
            !cache.mark_rejected(alias, None),
            "already rejected canonically"
        );
        assert!(!cache.can_replay(alias, None));
        assert!(cache.preview_path(shorts, None).is_none());
        assert!(cache.pin_replay_for_open(alias, None).is_none());
        assert!(cache.pin_candidate_for_handoff(shorts, None).is_none());

        cache.offer_stream(alias.to_owned(), 2, None);
        assert!(cache.candidate.is_none());
    }

    #[test]
    fn source_changed_preserves_resumable_across_matching_alias_and_drops_on_mismatch() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let watch = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let alias = "https://youtu.be/Tai4Dh1suDY?si=share";
        let staging = cache
            .open_cache()
            .unwrap()
            .begin_download_for_format(&replay_source_key(watch), DownloadJobId(3), Some("best"))
            .unwrap();
        cache.resumable = Some(ResumableReplayDownload {
            url: watch.to_owned(),
            source_key: replay_source_key(watch),
            source_generation: 1,
            format_selector: Some("best".to_owned()),
            staging,
            cached_probe: None,
        });

        cache.source_changed();
        assert!(cache.resumable.is_some());

        // While resolving the alias, try_start_with_demand preserves the resumable partial.
        let resolving_demand = PlaybackDemand {
            resolving: true,
            ..PlaybackDemand::default()
        };
        assert!(!cache.try_start_with_demand(2, Some(alias), &resolving_demand, false));
        assert!(cache.resumable.is_some());

        cache.offer_stream(alias.to_owned(), 2, Some("best".to_owned()));
        let resumable = cache
            .resumable
            .as_ref()
            .expect("matching canonical alias + format preserves resumable");
        assert_eq!(resumable.url, alias);
        assert_eq!(resumable.source_generation, 2);

        // Switching to a different format or URL clears resumable.
        cache.source_changed();
        cache.offer_stream(alias.to_owned(), 3, Some("worst".to_owned()));
        assert!(cache.resumable.is_none());
    }

    #[test]
    fn quarantine_rejected_candidate_non_permanent_skips_version_without_deleting_file() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/usr/bin/yt-dlp"));
        let watch = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let alias = "https://youtu.be/Tai4Dh1suDY";
        save_valid_youtube_wav(&mut cache, &replay_source_key(watch), 1, "Tai4Dh1suDY");

        let cand = cache
            .pin_replay_for_open(watch, None)
            .expect("candidate pinned");
        assert!(cache.quarantine_rejected_candidate(cand, false, "track mismatch"));
        assert_eq!(
            cache.read_only_stats().entry_count,
            1,
            "valid file stays on disk"
        );
        assert!(
            cache.pin_replay_for_open(alias, None).is_none(),
            "same version is temporarily skipped across aliases"
        );
        assert!(
            cache.acquire(alias, None).is_some(),
            "valid file remains usable for Save Video"
        );
    }

    use super::partial_fixtures::fragmented_video;

    fn downloading(cache: &mut SessionReplayCache, url: &str, selector: Option<&str>) -> PathBuf {
        cache.begin_test_download(url, selector, Some(20.0))
    }

    /// The running download makes way for playback.
    fn set_aside(cache: &mut SessionReplayCache) {
        let active = cache.active.take().expect("active download");
        cache.resumable = Some(ResumableReplayDownload {
            url: active.url,
            source_key: active.source_key,
            source_generation: active.source_generation,
            format_selector: active.format_selector,
            staging: active.staging,
            cached_probe: Some(CachedReplayProbe::of_duration(Some(20.0))),
        });
    }

    /// A private session has to end every download with the viewer's cookies, so none may run
    /// that the cache takes for one without them.
    #[cfg(unix)]
    #[test]
    fn a_resumed_download_leaves_out_cookies_that_were_taken_away() {
        use okp_core::replay_handoff::SchedulerConfig;
        use okp_core::youtube_access::ExternalCookies;

        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let steady = PlaybackDemand {
            playing: true,
            cache_duration: Some(12.0),
            time_pos: Some(2.0),
            duration: Some(20.0),
            since_last_seek: Some(Duration::from_secs(5)),
            ..PlaybackDemand::default()
        };
        for kept in [true, false] {
            let root = tempfile::tempdir().expect("cache dir");
            let tool = root.path().join("yt-dlp");
            // The page answers only to the cookies until it is open to everyone. The first
            // download fails and the next one stays.
            okp_test_fixtures::write_executable(
                &tool,
                format!(
                    r#"#!/usr/bin/env bash
root='{root}'
case " $* " in
  *" --dump-single-json "*)
    [[ " $* " == *" --cookies "* || -e "$root/open" ]] || exit 1
    echo '{{"_type":"video","id":"Tai4Dh1suDY","duration":20.0,"availability":"public","is_live":false}}'
    exit 0 ;;
esac
echo " $* " >> "$root/downloads"
[[ $(wc -l < "$root/downloads") -gt 1 ]] || exit 1
exec sleep 600
"#,
                    root = root.path().display()
                ),
            );
            let file = root.path().join("cookies.txt");
            std::fs::write(&file, "# Netscape HTTP Cookie File\n").unwrap();
            let cookies = ExternalCookies::File(file);
            let mut cache = cache_with(root.path(), tool.to_str());
            cache.scheduler = ReplayDownloadScheduler::with_config(SchedulerConfig {
                transient_retry_backoff: Duration::from_millis(15),
                ..SchedulerConfig::default()
            });
            let with_cookies_until =
                |cache: &mut SessionReplayCache, downloads: usize| -> Vec<bool> {
                    let deadline = Instant::now() + crate::WAIT_LIMIT;
                    loop {
                        cache.poll_with_demand(1, Some(url), &steady, false);
                        let log = std::fs::read_to_string(root.path().join("downloads"))
                            .unwrap_or_default();
                        if log.lines().count() == downloads {
                            break log
                                .lines()
                                .map(|call| call.contains(" --cookies "))
                                .collect();
                        }
                        assert!(Instant::now() < deadline, "{downloads}: {log}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                };

            cache.set_youtube_cookies(Some(&cookies));
            cache.offer_stream(url.to_owned(), 1, Some("best".to_owned()));
            let used = with_cookies_until(&mut cache, 1);
            assert_eq!(used, [true]);
            if !kept {
                std::fs::write(root.path().join("open"), b"").unwrap();
                cache.set_youtube_cookies(None);
            }
            let used = with_cookies_until(&mut cache, 2);
            assert_eq!(used, [true, kept]);
            assert_eq!(cache.share_download(url, Some("best")).is_none(), kept);
            cache.shutdown();
        }
    }

    fn unix_rules() -> PartialCopyRules {
        PartialCopyRules {
            reader_blocks_rename: false,
            min_lead_seconds: 2.0,
            ..PartialCopyRules::for_this_platform()
        }
    }

    #[test]
    fn a_page_reopened_while_its_copy_downloads_plays_from_disk_up_to_what_is_there() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY";
        let selector = Some("bestvideo+bestaudio/best");
        let directory = downloading(&mut cache, url, selector);
        let (video, first_fragment) = fragmented_video();
        let growing = directory.join("media.f401.mp4.part");
        let audio = directory.join("media.f251.webm");
        std::fs::write(&audio, b"finished audio").unwrap();
        std::fs::write(&growing, &video[..first_fragment + 2500]).unwrap();

        // Any address of the same page finds the download; another page or quality does not.
        let reopened = "https://youtu.be/Tai4Dh1suDY?si=abc";
        let replay = cache
            .open_partial_replay_with(reopened, selector, 0.0, &unix_rules())
            .expect("the downloaded start plays from disk");
        assert_eq!(replay.video, growing);
        assert_eq!(replay.audio, audio);
        assert_eq!(replay.boundary.engine_end(), Some(10.0));
        assert_eq!(replay.boundary.duration_seconds(), 20.0);
        for (other_url, other_selector) in [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", selector),
            (url, Some("best")),
            (url, None),
        ] {
            assert_eq!(
                cache.open_partial_replay_with(other_url, other_selector, 0.0, &unix_rules()),
                None
            );
        }
        // A start that is not on disk yet opens from the network, as today.
        assert_eq!(
            cache.open_partial_replay_with(url, selector, 9.0, &unix_rules()),
            None
        );

        // Inside what is on disk playback stays there; past it, and at its end, it
        // goes to the network at the same position.
        assert_eq!(replay.boundary.seek(5.0), PartialReplayStep::Disk);
        assert_eq!(
            replay.boundary.seek(9.0),
            PartialReplayStep::Reopen { at: 9.0 }
        );
        assert_eq!(
            replay.boundary.seek(15.0),
            PartialReplayStep::Reopen { at: 15.0 }
        );
        assert_eq!(
            replay.boundary.seek(500.0),
            PartialReplayStep::Reopen { at: 20.0 }
        );
        for last_position in [Some(10.0), Some(10.4), None, Some(f64::NAN)] {
            assert_eq!(
                replay.boundary.ended(last_position),
                PartialReplayStep::Reopen { at: 10.0 }
            );
        }
        assert_eq!(
            replay.boundary.ended(Some(7.5)),
            PartialReplayStep::Reopen { at: 7.5 }
        );

        // Every fragment is on disk but the downloader has not finished the file. The
        // page said twenty seconds, so this is the whole video, and it still has an end.
        std::fs::write(&growing, &video).unwrap();
        let unfinished = cache
            .open_partial_replay_with(reopened, selector, 15.0, &unix_rules())
            .expect("the page's duration vouches for the index");
        assert_eq!(unfinished.boundary.engine_end(), Some(20.0));
        std::fs::write(&growing, &video[..first_fragment + 2500]).unwrap();

        // Set aside for playback, the same files are still the copy.
        set_aside(&mut cache);
        assert_eq!(
            cache.open_partial_replay_with(reopened, selector, 0.0, &unix_rules()),
            Some(replay.clone())
        );

        // The download went on: asked again at the boundary, the copy reaches further.
        std::fs::write(&growing, &video[..first_fragment + 3999]).unwrap();
        let further = cache
            .open_partial_replay_with(reopened, selector, 10.0, &unix_rules())
            .expect("five more seconds are on disk");
        assert_eq!(further.boundary.engine_end(), Some(15.0));
        assert_eq!(further.boundary.seek(12.0), PartialReplayStep::Disk);
        // The copy handed out before keeps the boundary it was opened with.
        assert_eq!(replay.boundary.engine_end(), Some(10.0));

        // The duration of the page is known for a download set aside too.
        std::fs::write(&growing, &video).unwrap();
        let unfinished = cache
            .open_partial_replay_with(reopened, selector, 15.0, &unix_rules())
            .expect("the page's duration vouches for the index");
        assert_eq!(unfinished.boundary.engine_end(), Some(20.0));
        assert_eq!(
            unfinished.boundary.ended(Some(20.0)),
            PartialReplayStep::Finished
        );

        // The video is whole: no limit is left and its end is the end.
        std::fs::rename(&growing, directory.join("media.f401.mp4")).unwrap();
        std::fs::write(directory.join("media.f401.mp4"), &video).unwrap();
        let replay = cache
            .open_partial_replay_with(reopened, selector, 15.0, &unix_rules())
            .expect("the whole video is on disk");
        assert_eq!(replay.boundary.engine_end(), None);
        assert_eq!(replay.boundary.seek(19.9), PartialReplayStep::Disk);
        assert_eq!(
            replay.boundary.ended(Some(20.0)),
            PartialReplayStep::Finished
        );
        // Reading left the downloader's files as it wrote them.
        assert_eq!(std::fs::read(&audio).unwrap(), b"finished audio");
        assert_eq!(
            std::fs::read(directory.join("media.f401.mp4")).unwrap(),
            video
        );
    }

    #[test]
    fn a_copy_that_lacks_less_than_a_second_ends_as_the_video() {
        let ended_at = |covered_seconds| {
            let boundary = PartialReplayBoundary {
                covered_seconds,
                duration_seconds: 20.0,
                complete: false,
            };
            boundary.ended(Some(covered_seconds))
        };
        // Another open for half a second would only be a reload before the end.
        assert_eq!(ended_at(19.5), PartialReplayStep::Finished);
        assert_eq!(ended_at(18.5), PartialReplayStep::Reopen { at: 18.5 });
    }

    #[test]
    fn a_partial_copy_is_offered_only_where_a_full_copy_would_be() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let url = "https://www.youtube.com/watch?v=okvod12345";
        let directory = downloading(&mut cache, url, None);
        let (video, first_fragment) = fragmented_video();
        std::fs::write(directory.join("media.f251.webm"), b"finished audio").unwrap();
        std::fs::write(
            directory.join("media.f401.mp4.part"),
            &video[..first_fragment + 3999],
        )
        .unwrap();
        let open = |cache: &SessionReplayCache, rules: &PartialCopyRules| {
            cache
                .open_partial_replay_with(url, None, 0.0, rules)
                .is_some()
        };
        assert!(open(&cache, &unix_rules()));
        // The platform's own rules: fifteen seconds are on disk and ten are asked for,
        // but where a reader blocks a rename the download comes first.
        assert_eq!(
            cache.open_partial_replay(url, None, 0.0).is_some(),
            !cfg!(windows)
        );
        assert_eq!(cache.open_partial_replay(url, None, 5.5), None);
        let blocking = PartialCopyRules {
            reader_blocks_rename: true,
            ..unix_rules()
        };
        assert!(!open(&cache, &blocking));

        cache.private_session = true;
        assert!(!open(&cache, &unix_rules()), "private session");
        cache.private_session = false;
        cache.enabled = false;
        assert!(!open(&cache, &unix_rules()), "cache off");
        cache.enabled = true;

        for stop in ["cancelled", "disarmed"] {
            let active = cache.active.as_mut().expect("active download");
            active.cancelled_by_user = stop == "cancelled";
            active.disarmed = stop == "disarmed";
            assert!(!open(&cache, &unix_rules()), "{stop}");
        }
        let active = cache.active.as_mut().expect("active download");
        active.cancelled_by_user = false;
        active.disarmed = false;
        assert!(open(&cache, &unix_rules()));

        // A selection the engine refused this session is not played from a partial copy either.
        cache.mark_rejected(url, None);
        assert!(!open(&cache, &unix_rules()), "refused selection");
        cache.rejected.clear();

        // A cancelled download takes its partial copy with it.
        let active = cache.active.take().expect("active download");
        cache.abandon(active.staging);
        assert!(!open(&cache, &unix_rules()));
        assert!(!directory.exists());
    }

    #[test]
    fn a_download_the_viewer_cancelled_starts_again_only_when_the_viewer_opens_a_page() {
        let root = tempfile::tempdir().expect("cache dir");
        let mut cache = cache_with(root.path(), Some("/bin/false"));
        let url = "https://example.com/long";
        let other = "https://example.com/other";
        let selector = Some("best".to_owned());
        downloading(&mut cache, url, selector.as_deref());
        cache.cancel_by_viewer();
        cache.finish_test_cancel();

        // The player goes on with the same page by itself: the cancel holds.
        cache.offer_continued_stream(url.to_owned(), 2, selector.clone());
        assert_eq!(cache.armed_url(), None);
        // Another quality of the page, or another page, was not what they cancelled.
        cache.offer_continued_stream(url.to_owned(), 3, None);
        assert_eq!(cache.armed_url(), Some(url));
        cache.offer_continued_stream(other.to_owned(), 4, selector.clone());
        assert_eq!(cache.armed_url(), Some(other));
        cache.offer_continued_stream(url.to_owned(), 5, selector.clone());
        assert_eq!(cache.armed_url(), None, "the cancel still holds");

        // The viewer opens the page: a new viewing.
        cache.offer_stream(url.to_owned(), 6, selector.clone());
        assert_eq!(cache.armed_url(), Some(url));
        cache.offer_continued_stream(url.to_owned(), 7, selector);
        assert_eq!(cache.armed_url(), Some(url));

        // A download set aside for playback can be cancelled too.
        downloading(&mut cache, other, None);
        set_aside(&mut cache);
        cache.cancel_by_viewer();
        cache.offer_continued_stream(other.to_owned(), 8, None);
        assert_eq!(cache.armed_url(), None);
        cache.offer_stream(other.to_owned(), 9, None);

        // A download the player stopped by itself is no cancel of the viewer's.
        downloading(&mut cache, other, None);
        cache.cancel_active();
        cache.finish_test_cancel();
        cache.offer_continued_stream(other.to_owned(), 10, None);
        assert_eq!(cache.armed_url(), Some(other));
    }
}
