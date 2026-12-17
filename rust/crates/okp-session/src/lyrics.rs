//! Local sidecar + on-demand LRCLIB lyrics orchestration for [`crate::Session`].
//!
//! Sidecar discovery, bounded UTF-8 loading, LRC parsing, LRCLIB HTTP matching,
//! bounded disk caching, privacy/opt-in rules, fallback copy, and active-line
//! timing all live in [`okp_core::lyrics`], [`okp_core::lrclib`], and
//! [`okp_core::lrc`]. This module owns the asynchronous off-thread workers,
//! strict source-generation and request-id stale-result guards, and the typed
//! [`LyricsView`] / [`LyricsLookupView`] query projections so shells never read
//! `.lrc` files, hit LRCLIB, manage caches, or parse timestamps themselves.
//!
//! [`SessionLyrics`] is also the shell-facing coordinator for a shell that drives its
//! own engine (Linux GTK): the shell reports what it plays through
//! [`SessionLyrics::observe`], drains finished loads with [`SessionLyrics::poll`] on its
//! own tick, and renders [`SessionLyrics::view`]; the session engine does the same for
//! its clients.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use okp_core::lrc::practice::{Hints, Phrase, Practice, PracticeView, Role};
use okp_core::lrclib::{
    DEFAULT_LRCLIB_BASE_URL, DEFAULT_LRCLIB_TIMEOUT_MS, LYRICS_LOADING_LOCAL_MESSAGE,
    LYRICS_LOADING_ONLINE_DETAIL, LYRICS_LOADING_ONLINE_MESSAGE,
    LYRICS_MISSING_DETAIL_LOCAL_AND_ONLINE, LYRICS_MISSING_DETAIL_LOCAL_ONLY,
    LYRICS_MISSING_METADATA_DETAIL, LYRICS_MISSING_METADATA_MESSAGE, LYRICS_PRIVATE_SESSION_DETAIL,
    LYRICS_PRIVATE_SESSION_MESSAGE, LrcLibConfig, LrcLibTransport, LyricsLookupPolicy,
    LyricsMetadata, LyricsOrigin, OnlineLookupPermission, ResolvedLyrics, ResolvedLyricsStatus,
    UreqLrcLibTransport, normalize_base_url, resolve_local, resolve_online, validate_timeout_ms,
};
use okp_core::lyrics::{LYRICS_HEADER, LocalLyrics, LocalLyricsStatus, load_sidecar};
use serde::{Deserialize, Serialize};

use crate::protocol::{AudioMetadata, DispatchResult, MediaSource, RejectReason};

/// Resolution state of local lyrics for the current track (backward-compatible M25 query).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsState {
    /// No loaded audio-only track (idle, opening, error, or video).
    Unavailable,
    /// Local sidecar lookup is running on a background thread.
    Loading,
    /// Synced `.lrc` sheet with timestamps; highlight, auto-scroll, and seek are active.
    Synced,
    /// Plain untimed `.lrc` sheet; static readable scroll without seek.
    Plain,
    /// No local `.lrc` sidecar exists for this track.
    Missing,
    /// A sidecar file exists but is unreadable, oversized, invalid UTF-8, or contains no lines.
    Invalid,
}

/// Resolution state of local + on-demand LRCLIB lyrics for the current track (M26 query).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsLookupState {
    /// No loaded audio-only track (idle, opening, error, or video).
    Unavailable,
    /// Local sidecar/cache check or online LRCLIB lookup is running.
    Loading,
    /// Synced `.lrc` sheet with timestamps; highlight, auto-scroll, and seek are active.
    Synced,
    /// Plain untimed lyrics; static readable scroll without seek.
    Plain,
    /// Track is explicitly marked instrumental (from LRCLIB or cached instrumental entry).
    Instrumental,
    /// No local sidecar or cached lyrics yet (or lookup cancelled).
    Missing,
    /// Local sidecar file exists but is unreadable, oversized, invalid UTF-8, or contains no lines.
    Invalid,
    /// Online LRCLIB lookup completed with no matching lyrics.
    NotFound,
    /// Online LRCLIB lookup failed (timeout, network error, invalid server response).
    Error,
}

/// Where the currently projected lyrics came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsSourceKind {
    None,
    Sidecar,
    Cache,
    LrclibExact,
    LrclibSearch,
    /// Lyrics delivered with a karaoke job ([`crate::karaoke`]).
    Karaoke,
}

impl From<LyricsOrigin> for LyricsSourceKind {
    fn from(origin: LyricsOrigin) -> Self {
        match origin {
            LyricsOrigin::None => Self::None,
            LyricsOrigin::Sidecar => Self::Sidecar,
            LyricsOrigin::Cache => Self::Cache,
            LyricsOrigin::LrclibExact => Self::LrclibExact,
            LyricsOrigin::LrclibSearch => Self::LrclibSearch,
            LyricsOrigin::Karaoke => Self::Karaoke,
        }
    }
}

/// Session commands for on-demand Level 1 LRCLIB lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LyricsAction {
    /// In-memory choices for the current sheet. Only Stage projections use them.
    Practice {
        generation: u64,
        role: Role,
        hints: Hints,
    },
    /// Loop the selected phrase using the playback engine, optionally with stem guidance.
    LoopPhrase {
        generation: u64,
        first_line: usize,
        line_count: usize,
        guide: bool,
    },
    /// Only clear the active Stage loop, leaving other A–B selections alone.
    EndPhrase { generation: u64 },
    /// Explicitly request on-demand Level 1 LRCLIB lookup for the current audio track.
    Lookup {},
    /// Cancel an in-flight online lyrics lookup for the current track.
    Cancel {},
    /// Override the LRCLIB endpoint and/or request timeout for this session.
    Configure {
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
}

/// One timed word inside an enhanced LRC lyric line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LyricsWordView {
    pub time_seconds: f64,
    pub text: String,
}

/// One renderable lyric line projected for a shell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LyricsLineView {
    /// Timestamp in seconds (`0.0` for plain untimed lyrics).
    pub time_seconds: f64,
    /// Renderable line text (`"♪"` for an intentional instrumental gap in a synced sheet).
    pub text: String,
    /// True when this row represents an empty/instrumental gap line.
    pub is_gap: bool,
    /// Enhanced per-word timings when present; omitted when empty for ABI compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<LyricsWordView>,
}

/// What a shell renders for local lyrics of the current track (`Query::Lyrics`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LyricsView {
    /// The media source this view belongs to, or `None` when `state` is `unavailable`.
    /// Shells compare this against their active track so stale lyrics never render.
    pub source: Option<MediaSource>,
    /// Generation counter incremented on every accepted `open` or `close`.
    pub generation: u64,
    /// Canonical header (`"LYRICS"` or `"LYRICS · NOT SYNCED"`).
    pub header: String,
    pub state: LyricsState,
    /// Honest fallback message when `state` is `missing` or `invalid`.
    pub message: Option<String>,
    /// Renderable lines; empty for `unavailable`, `loading`, `missing`, and `invalid`.
    pub lines: Vec<LyricsLineView>,
    /// Index of the active line at the projected playback position (synced only).
    pub active_index: Option<usize>,
}

/// Local + on-demand LRCLIB lyrics shared by `LyricsLookup` and `LyricsStage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LyricsLookupView {
    /// The media source this view belongs to, or `None` when `state` is `unavailable`.
    pub source: Option<MediaSource>,
    /// Generation counter incremented on every accepted `open` or `close`.
    pub generation: u64,
    /// Canonical header (`"LYRICS"` or `"LYRICS · NOT SYNCED"`).
    pub header: String,
    pub state: LyricsLookupState,
    /// Where the lyrics came from (`sidecar`, `cache`, `lrclib_exact`, `lrclib_search`, `none`).
    pub origin: LyricsSourceKind,
    /// Honest status message for loading, instrumental, missing, not_found, invalid, or error states.
    pub message: Option<String>,
    /// Optional secondary guidance text for the shell's status state.
    pub detail: Option<String>,
    /// Renderable lines; empty unless `state` is `synced` or `plain`.
    pub lines: Vec<LyricsLineView>,
    /// Index of the active line at the projected playback position (synced only).
    pub active_index: Option<usize>,
    /// Only `LyricsStage` can include current and imminent transitions.
    /// Omitted for static line-only highlights and all `LyricsLookup` replies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage: Vec<okp_core::lrc::StageCue>,
    /// Stage-only projection for duet parts, memory hints and the active loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub practice: Option<PracticeView>,
    /// True while an explicit online LRCLIB lookup is in flight and cancellable.
    pub lookup_in_flight: bool,
    /// True when the shell should offer an explicit online lookup / retry button.
    pub can_lookup_online: bool,
    /// True when Private Session currently suppresses online lookup and cache writes.
    pub private_session: bool,
}

pub(crate) trait LyricsLoader: Send + Sync {
    fn load_local(
        &self,
        path: Option<&Path>,
        metadata: &LyricsMetadata,
        cache_root: Option<&Path>,
    ) -> ResolvedLyrics;

    fn load_online(
        &self,
        path: Option<&Path>,
        metadata: &LyricsMetadata,
        cache_root: Option<&Path>,
        config: &LrcLibConfig,
        policy: LyricsLookupPolicy,
        cancel: &AtomicBool,
    ) -> ResolvedLyrics;
}

struct HostLyricsLoader {
    transport: Arc<dyn LrcLibTransport>,
}

impl Default for HostLyricsLoader {
    fn default() -> Self {
        Self {
            transport: Arc::new(UreqLrcLibTransport),
        }
    }
}

impl LyricsLoader for HostLyricsLoader {
    fn load_local(
        &self,
        path: Option<&Path>,
        metadata: &LyricsMetadata,
        cache_root: Option<&Path>,
    ) -> ResolvedLyrics {
        resolve_local(path, metadata, cache_root)
    }

    fn load_online(
        &self,
        path: Option<&Path>,
        metadata: &LyricsMetadata,
        cache_root: Option<&Path>,
        config: &LrcLibConfig,
        policy: LyricsLookupPolicy,
        cancel: &AtomicBool,
    ) -> ResolvedLyrics {
        resolve_online(
            path,
            metadata,
            cache_root,
            config,
            policy,
            cancel,
            self.transport.as_ref(),
        )
    }
}

struct FinishedLoad {
    generation: u64,
    request_id: u64,
    source: MediaSource,
    lyrics: ResolvedLyrics,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LyricsProjection {
    Native,
    Lines,
    Stage,
}

enum LoadedData {
    Unavailable,
    LoadingLocal,
    LoadingOnline,
    Ready(ResolvedLyrics),
}

/// Session-owned local + on-demand LRCLIB lyrics state with background workers
/// and strict source-generation + request-id rejection of stale results.
pub struct SessionLyrics {
    pub(crate) practice: Practice,
    generation: u64,
    request_id: u64,
    requested_source: Option<MediaSource>,
    loaded_source: Option<MediaSource>,
    metadata: LyricsMetadata,
    last_cache_probe_key: Option<String>,
    private_session: bool,
    cache_dir: Option<PathBuf>,
    config: LrcLibConfig,
    data: LoadedData,
    cancel: Arc<AtomicBool>,
    /// Finished loads in arrival order. A queue, not a slot: a superseded worker that
    /// finishes after the current one must not overwrite the current result.
    inbox: Arc<Mutex<Vec<FinishedLoad>>>,
    waker: Arc<dyn Fn() + Send + Sync>,
    loader: Arc<dyn LyricsLoader>,
    /// Lyrics a finished karaoke job brought for `.0`; shown unless a local sidecar sheet exists.
    karaoke: Option<(MediaSource, ResolvedLyrics)>,
}

impl SessionLyrics {
    /// A coordinator whose background loads call `waker` when they finish. `cache_dir`
    /// holds fetched LRCLIB lyrics (`None`: no disk cache). `observe` never goes online;
    /// only an explicit [`LyricsAction::Lookup`] through [`Self::dispatch`] contacts LRCLIB.
    pub fn new(
        waker: Arc<dyn Fn() + Send + Sync>,
        cache_dir: Option<PathBuf>,
        configured_base_url: Option<String>,
    ) -> Self {
        Self::with_loader(
            waker,
            cache_dir,
            configured_base_url,
            Arc::new(HostLyricsLoader::default()),
        )
    }

    pub(crate) fn with_loader(
        waker: Arc<dyn Fn() + Send + Sync>,
        cache_dir: Option<PathBuf>,
        configured_base_url: Option<String>,
        loader: Arc<dyn LyricsLoader>,
    ) -> Self {
        let base_url = configured_base_url
            .as_deref()
            .and_then(|raw| normalize_base_url(raw).ok())
            .unwrap_or_else(|| DEFAULT_LRCLIB_BASE_URL.to_owned());
        Self {
            generation: 0,
            practice: Practice::default(),
            request_id: 0,
            requested_source: None,
            loaded_source: None,
            metadata: LyricsMetadata::default(),
            last_cache_probe_key: None,
            private_session: false,
            cache_dir,
            config: LrcLibConfig {
                base_url,
                timeout: Duration::from_millis(DEFAULT_LRCLIB_TIMEOUT_MS),
            },
            data: LoadedData::Unavailable,
            cancel: Arc::new(AtomicBool::new(false)),
            inbox: Arc::new(Mutex::new(Vec::new())),
            waker,
            loader,
            karaoke: None,
        }
    }

    /// Start a new media generation on every accepted `open` or `close`.
    /// Cancels any in-flight local or online load and immediately discards the
    /// previous track's lyrics so stale data can never follow a track switch.
    pub fn begin_source(&mut self) -> bool {
        let changed = self.requested_source.is_some()
            || self.loaded_source.is_some()
            || !matches!(self.data, LoadedData::Unavailable);
        self.practice = Practice::default();
        self.generation = self.generation.wrapping_add(1);
        self.request_id = self.request_id.wrapping_add(1);
        self.cancel_in_flight();
        self.requested_source = None;
        self.loaded_source = None;
        self.metadata = LyricsMetadata::default();
        self.last_cache_probe_key = None;
        self.data = LoadedData::Unavailable;
        self.karaoke = None;
        self.clear_inbox();
        changed
    }

    /// Show lyrics delivered by a karaoke job for `source` (or drop them with `None`).
    /// A local sidecar sheet still wins; returns whether the projection may have changed.
    pub fn set_karaoke(
        &mut self,
        source: Option<&MediaSource>,
        lyrics: Option<ResolvedLyrics>,
    ) -> bool {
        let next = source.cloned().zip(lyrics);
        if self.karaoke == next {
            return false;
        }
        self.karaoke = next;
        true
    }

    fn karaoke_override(&self) -> Option<&ResolvedLyrics> {
        let (source, lyrics) = self.karaoke.as_ref()?;
        if self.requested_source.as_ref() != Some(source) {
            return None;
        }
        let sidecar_sheet = matches!(
            &self.data,
            LoadedData::Ready(resolved)
                if resolved.origin == LyricsOrigin::Sidecar
                    && matches!(resolved.status, ResolvedLyricsStatus::Synced | ResolvedLyricsStatus::Plain)
        );
        (!sidecar_sheet).then_some(lyrics)
    }

    /// Update privacy state immediately when Private Session toggles.
    /// Turning Private Session on cancels any in-flight online lookup at once.
    pub fn set_private(&mut self, private_session: bool) -> bool {
        if self.private_session == private_session {
            return false;
        }
        self.private_session = private_session;
        if private_session && matches!(self.data, LoadedData::LoadingOnline) {
            self.request_id = self.request_id.wrapping_add(1);
            self.cancel_in_flight();
            self.clear_inbox();
            self.loaded_source = self.requested_source.clone();
            self.data = LoadedData::Ready(ResolvedLyrics::missing());
        }
        self.requested_source.is_some() || self.loaded_source.is_some()
    }

    /// Reconcile against the current loaded media, audio tags, duration, and
    /// privacy mode. Never initiates network traffic on its own.
    pub fn observe(
        &mut self,
        source: Option<&MediaSource>,
        audio_metadata: Option<&AudioMetadata>,
        duration_seconds: Option<f64>,
        private_session: bool,
    ) -> bool {
        let mut changed = self.set_private(private_session);
        let Some((source, audio)) = source.zip(audio_metadata) else {
            return self.clear_to_unavailable() || changed;
        };

        let next_metadata = LyricsMetadata {
            title: audio.title.clone(),
            artist: audio.artist.clone(),
            album: audio.album.clone(),
            duration_seconds,
        };

        if self.requested_source.as_ref() == Some(source) {
            if self.metadata != next_metadata {
                let had_lookup_metadata = self.metadata.has_lookup_metadata();
                self.metadata = next_metadata;
                if self.metadata.has_lookup_metadata() != had_lookup_metadata {
                    changed = true;
                }
                // Tags or duration often arrive one observation after initial load.
                // If we only have `Missing` so far, re-probe local cache (zero network!)
                // when the cache key changes so reopened cached tracks hit immediately.
                let next_key = self.metadata.cache_key();
                if next_key.is_some()
                    && next_key != self.last_cache_probe_key
                    && matches!(
                        &self.data,
                        LoadedData::Ready(resolved)
                            if resolved.status == ResolvedLyricsStatus::Missing
                    )
                {
                    self.last_cache_probe_key = next_key;
                    self.request_id = self.request_id.wrapping_add(1);
                    self.cancel_in_flight();
                    self.clear_inbox();
                    if self.spawn_local_load(self.generation, self.request_id, source.clone()) {
                        self.data = LoadedData::LoadingLocal;
                        changed = true;
                    }
                }
            }
            return changed;
        }

        // Source changed without a prior `begin_source` (e.g., engine-driven change).
        self.practice = Practice::default();
        self.generation = self.generation.wrapping_add(1);
        self.request_id = self.request_id.wrapping_add(1);
        self.cancel_in_flight();
        self.clear_inbox();
        self.requested_source = Some(source.clone());
        self.metadata = next_metadata;
        self.last_cache_probe_key = self.metadata.cache_key();
        self.loaded_source = None;

        if self.spawn_local_load(self.generation, self.request_id, source.clone()) {
            self.data = LoadedData::LoadingLocal;
        } else {
            self.loaded_source = Some(source.clone());
            self.data = LoadedData::Ready(ResolvedLyrics::from_local(LocalLyrics::invalid()));
        }
        true
    }

    pub(crate) fn is_generation(&self, generation: u64) -> bool {
        self.generation == generation && self.requested_source.is_some()
    }

    fn sheet(&self, generation: u64) -> Option<&okp_core::lrc::LrcDocument> {
        if !self.is_generation(generation) {
            return None;
        }
        let resolved = self.karaoke_override().or(match &self.data {
            LoadedData::Ready(data) => Some(data),
            _ => None,
        })?;
        (resolved.status == ResolvedLyricsStatus::Synced).then_some(&resolved.document)
    }

    pub(crate) fn phrase(
        &self,
        generation: u64,
        first: usize,
        count: usize,
        guide: bool,
    ) -> Option<Phrase> {
        Phrase::new(
            self.sheet(generation)?,
            first,
            count,
            self.metadata.duration_seconds,
            guide,
        )
    }

    /// Handle an explicit `Command::Lyrics` action. Returns `(reply, state_changed)`.
    pub fn dispatch(&mut self, action: &LyricsAction) -> (DispatchResult, bool) {
        match action {
            LyricsAction::Practice {
                generation,
                role,
                hints,
            } if self.sheet(*generation).is_some() => {
                self.practice.role = *role;
                self.practice.hints = *hints;
                (DispatchResult::Applied {}, true)
            }
            LyricsAction::Practice { .. }
            | LyricsAction::LoopPhrase { .. }
            | LyricsAction::EndPhrase { .. } => (
                DispatchResult::Rejected {
                    reason: RejectReason::Unavailable,
                    message: "Practice needs an active synced track and playback session"
                        .to_owned(),
                },
                false,
            ),
            LyricsAction::Configure {
                base_url,
                timeout_ms,
            } => {
                let next_base = match base_url {
                    Some(raw) => match normalize_base_url(raw) {
                        Ok(normalized) => normalized,
                        Err(message) => {
                            return (
                                DispatchResult::Rejected {
                                    reason: RejectReason::InvalidArgument,
                                    message: message.to_owned(),
                                },
                                false,
                            );
                        }
                    },
                    None => DEFAULT_LRCLIB_BASE_URL.to_owned(),
                };
                let next_timeout = match timeout_ms {
                    Some(ms) => match validate_timeout_ms(*ms) {
                        Ok(duration) => duration,
                        Err(message) => {
                            return (
                                DispatchResult::Rejected {
                                    reason: RejectReason::InvalidArgument,
                                    message: message.to_owned(),
                                },
                                false,
                            );
                        }
                    },
                    None => Duration::from_millis(DEFAULT_LRCLIB_TIMEOUT_MS),
                };
                self.config = LrcLibConfig {
                    base_url: next_base,
                    timeout: next_timeout,
                };
                (DispatchResult::Applied {}, false)
            }
            LyricsAction::Cancel {} => {
                if !matches!(self.data, LoadedData::LoadingOnline) {
                    return (DispatchResult::NoOp {}, false);
                }
                self.request_id = self.request_id.wrapping_add(1);
                self.cancel_in_flight();
                self.clear_inbox();
                self.loaded_source = self.requested_source.clone();
                self.data = LoadedData::Ready(ResolvedLyrics::cancelled());
                (DispatchResult::Applied {}, true)
            }
            LyricsAction::Lookup {} => {
                let Some(source) = self.requested_source.clone() else {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::NoActiveMedia,
                            message: "Online lyrics lookup needs a loaded audio track".to_owned(),
                        },
                        false,
                    );
                };
                if matches!(self.data, LoadedData::LoadingOnline) {
                    return (DispatchResult::NoOp {}, false);
                }
                if let LoadedData::Ready(resolved) = &self.data
                    && matches!(
                        resolved.status,
                        ResolvedLyricsStatus::Synced
                            | ResolvedLyricsStatus::Plain
                            | ResolvedLyricsStatus::Instrumental
                            | ResolvedLyricsStatus::Invalid
                    )
                {
                    return (DispatchResult::NoOp {}, false);
                }

                let policy = LyricsLookupPolicy {
                    private_session: self.private_session,
                    online_requested: true,
                };
                match policy.evaluate(&self.metadata) {
                    OnlineLookupPermission::BlockedByPrivacy => {
                        return (
                            DispatchResult::Rejected {
                                reason: RejectReason::Unavailable,
                                message: LYRICS_PRIVATE_SESSION_MESSAGE.to_owned(),
                            },
                            false,
                        );
                    }
                    OnlineLookupPermission::MissingMetadata => {
                        return (
                            DispatchResult::Rejected {
                                reason: RejectReason::Unavailable,
                                message: LYRICS_MISSING_METADATA_MESSAGE.to_owned(),
                            },
                            false,
                        );
                    }
                    OnlineLookupPermission::NotRequested => {
                        return (DispatchResult::NoOp {}, false);
                    }
                    OnlineLookupPermission::Allowed => {}
                }

                self.request_id = self.request_id.wrapping_add(1);
                self.cancel_in_flight();
                self.clear_inbox();
                if self.spawn_online_load(self.generation, self.request_id, source.clone(), policy)
                {
                    self.data = LoadedData::LoadingOnline;
                    (DispatchResult::Applied {}, true)
                } else {
                    self.loaded_source = Some(source);
                    self.data = LoadedData::Ready(ResolvedLyrics::error());
                    (DispatchResult::Applied {}, true)
                }
            }
        }
    }

    /// Apply a completed background load if it still matches the active
    /// generation, request_id, and source; drop stale completions silently.
    pub fn poll(&mut self) -> bool {
        let finished = std::mem::take(
            &mut *self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let Some(finished) = finished.into_iter().rev().find(|finished| {
            finished.generation == self.generation
                && finished.request_id == self.request_id
                && self.requested_source.as_ref() == Some(&finished.source)
        }) else {
            return false;
        };
        self.loaded_source = Some(finished.source);
        self.data = LoadedData::Ready(finished.lyrics);
        true
    }

    /// Project the backward-compatible M25 `LyricsView` at `position_seconds`.
    #[must_use]
    pub fn view(&self, position_seconds: Option<f64>) -> LyricsView {
        if let Some(karaoke) = self.karaoke_override() {
            return project_local(
                self.requested_source.clone(),
                self.generation,
                &karaoke.to_local_compat(),
                position_seconds,
            );
        }
        match &self.data {
            LoadedData::Unavailable => LyricsView {
                source: None,
                generation: self.generation,
                header: LYRICS_HEADER.to_owned(),
                state: LyricsState::Unavailable,
                message: None,
                lines: Vec::new(),
                active_index: None,
            },
            LoadedData::LoadingLocal | LoadedData::LoadingOnline => LyricsView {
                source: self.requested_source.clone(),
                generation: self.generation,
                header: LYRICS_HEADER.to_owned(),
                state: LyricsState::Loading,
                message: None,
                lines: Vec::new(),
                active_index: None,
            },
            LoadedData::Ready(resolved) => {
                let compat = resolved.to_local_compat();
                project_local(
                    self.loaded_source.clone(),
                    self.generation,
                    &compat,
                    position_seconds,
                )
            }
        }
    }

    /// Project the rich M26 `LyricsLookupView` at `position_seconds`.
    #[must_use]
    pub fn lookup_view(&self, position_seconds: Option<f64>) -> LyricsLookupView {
        self.project_view(position_seconds, LyricsProjection::Native)
    }

    /// Keep the v1 wire format line-only, including its original seek points.
    pub(crate) fn line_view(&self, position_seconds: Option<f64>) -> LyricsLookupView {
        self.project_view(position_seconds, LyricsProjection::Lines)
    }

    /// Opt into word-accurate seek points and a short window of Stage transitions.
    #[must_use]
    pub fn stage_view(&self, position_seconds: Option<f64>) -> LyricsLookupView {
        let mut view = self.project_view(position_seconds, LyricsProjection::Stage);
        if view.state == LyricsLookupState::Synced {
            view.practice = self.practice.project(
                view.lines
                    .iter_mut()
                    .map(|line| (&mut line.text, line.is_gap)),
            );
        }
        view
    }

    fn project_view(
        &self,
        position_seconds: Option<f64>,
        projection: LyricsProjection,
    ) -> LyricsLookupView {
        let can_offer_online = !self.private_session && self.metadata.has_lookup_metadata();
        if let Some(karaoke) = self.karaoke_override() {
            return project_lookup(
                self,
                self.requested_source.clone(),
                karaoke,
                position_seconds,
                projection,
                false,
            );
        }
        match &self.data {
            LoadedData::Unavailable => LyricsLookupView {
                source: None,
                generation: self.generation,
                header: LYRICS_HEADER.to_owned(),
                state: LyricsLookupState::Unavailable,
                origin: LyricsSourceKind::None,
                message: None,
                detail: None,
                lines: Vec::new(),
                active_index: None,
                stage: Vec::new(),
                practice: None,
                lookup_in_flight: false,
                can_lookup_online: false,
                private_session: self.private_session,
            },
            LoadedData::LoadingLocal => LyricsLookupView {
                source: self.requested_source.clone(),
                generation: self.generation,
                header: LYRICS_HEADER.to_owned(),
                state: LyricsLookupState::Loading,
                origin: LyricsSourceKind::None,
                message: Some(LYRICS_LOADING_LOCAL_MESSAGE.to_owned()),
                detail: None,
                lines: Vec::new(),
                active_index: None,
                stage: Vec::new(),
                practice: None,
                lookup_in_flight: false,
                can_lookup_online: false,
                private_session: self.private_session,
            },
            LoadedData::LoadingOnline => LyricsLookupView {
                source: self.requested_source.clone(),
                generation: self.generation,
                header: LYRICS_HEADER.to_owned(),
                state: LyricsLookupState::Loading,
                origin: LyricsSourceKind::None,
                message: Some(LYRICS_LOADING_ONLINE_MESSAGE.to_owned()),
                detail: Some(LYRICS_LOADING_ONLINE_DETAIL.to_owned()),
                lines: Vec::new(),
                active_index: None,
                stage: Vec::new(),
                practice: None,
                lookup_in_flight: true,
                can_lookup_online: false,
                private_session: self.private_session,
            },
            LoadedData::Ready(resolved) => project_lookup(
                self,
                self.loaded_source.clone(),
                resolved,
                position_seconds,
                projection,
                can_offer_online,
            ),
        }
    }

    fn clear_to_unavailable(&mut self) -> bool {
        if self.requested_source.is_none()
            && self.loaded_source.is_none()
            && matches!(self.data, LoadedData::Unavailable)
        {
            return false;
        }
        self.request_id = self.request_id.wrapping_add(1);
        self.cancel_in_flight();
        self.requested_source = None;
        self.loaded_source = None;
        self.metadata = LyricsMetadata::default();
        self.last_cache_probe_key = None;
        self.data = LoadedData::Unavailable;
        self.karaoke = None;
        self.practice = Practice::default();
        self.clear_inbox();
        true
    }

    fn cancel_in_flight(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
    }

    fn clear_inbox(&self) {
        *self
            .inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Vec::new();
    }

    fn spawn_local_load(&self, generation: u64, request_id: u64, source: MediaSource) -> bool {
        let local_path = source.local_path();
        let metadata = self.metadata.clone();
        let cache_dir = self.cache_dir.clone();
        let cancel = Arc::clone(&self.cancel);
        let inbox = Arc::clone(&self.inbox);
        let waker = Arc::clone(&self.waker);
        let loader = Arc::clone(&self.loader);
        thread::Builder::new()
            .name("okp-session-lyrics".to_owned())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let lyrics =
                    loader.load_local(local_path.as_deref(), &metadata, cache_dir.as_deref());
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                inbox
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(FinishedLoad {
                        generation,
                        request_id,
                        source,
                        lyrics,
                    });
                waker();
            })
            .is_ok()
    }

    fn spawn_online_load(
        &self,
        generation: u64,
        request_id: u64,
        source: MediaSource,
        policy: LyricsLookupPolicy,
    ) -> bool {
        let local_path = source.local_path();
        let metadata = self.metadata.clone();
        let cache_dir = self.cache_dir.clone();
        let config = self.config.clone();
        let cancel = Arc::clone(&self.cancel);
        let inbox = Arc::clone(&self.inbox);
        let waker = Arc::clone(&self.waker);
        let loader = Arc::clone(&self.loader);
        thread::Builder::new()
            .name("okp-session-lrclib".to_owned())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let lyrics = loader.load_online(
                    local_path.as_deref(),
                    &metadata,
                    cache_dir.as_deref(),
                    &config,
                    policy,
                    &cancel,
                );
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                inbox
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(FinishedLoad {
                        generation,
                        request_id,
                        source,
                        lyrics,
                    });
                waker();
            })
            .is_ok()
    }
}

/// Project local lyrics into the [`LyricsView`] a shell renders, the active line at
/// `position_seconds`.
#[must_use]
pub fn project_local(
    source: Option<MediaSource>,
    generation: u64,
    local: &LocalLyrics,
    position_seconds: Option<f64>,
) -> LyricsView {
    let state = match local.status {
        LocalLyricsStatus::Synced => LyricsState::Synced,
        LocalLyricsStatus::Plain => LyricsState::Plain,
        LocalLyricsStatus::Missing => LyricsState::Missing,
        LocalLyricsStatus::Invalid => LyricsState::Invalid,
    };
    let lines = match local.status {
        LocalLyricsStatus::Synced | LocalLyricsStatus::Plain => local
            .document
            .lines
            .iter()
            .map(|line| {
                let (text, is_gap) = LocalLyrics::display_line_text(line);
                LyricsLineView {
                    time_seconds: line.time_seconds,
                    text: text.to_owned(),
                    is_gap,
                    words: line
                        .words
                        .iter()
                        .map(|word| LyricsWordView {
                            time_seconds: word.time_seconds,
                            text: word.text.clone(),
                        })
                        .collect(),
                }
            })
            .collect(),
        LocalLyricsStatus::Missing | LocalLyricsStatus::Invalid => Vec::new(),
    };
    let active_index = position_seconds.and_then(|pos| local.active_index(pos));
    LyricsView {
        source,
        generation,
        header: local.header().to_owned(),
        state,
        message: local.fallback_message().map(str::to_owned),
        lines,
        active_index,
    }
}

fn project_lookup(
    session: &SessionLyrics,
    source: Option<MediaSource>,
    resolved: &ResolvedLyrics,
    position_seconds: Option<f64>,
    projection: LyricsProjection,
    can_offer_online: bool,
) -> LyricsLookupView {
    let stage = projection == LyricsProjection::Stage;
    let private_session = session.private_session;
    let has_metadata = session.metadata.has_lookup_metadata();
    let state = match resolved.status {
        ResolvedLyricsStatus::Synced => LyricsLookupState::Synced,
        ResolvedLyricsStatus::Plain => LyricsLookupState::Plain,
        ResolvedLyricsStatus::Instrumental => LyricsLookupState::Instrumental,
        ResolvedLyricsStatus::Missing | ResolvedLyricsStatus::Cancelled => {
            LyricsLookupState::Missing
        }
        ResolvedLyricsStatus::Invalid => LyricsLookupState::Invalid,
        ResolvedLyricsStatus::NotFound => LyricsLookupState::NotFound,
        ResolvedLyricsStatus::Timeout | ResolvedLyricsStatus::Error => LyricsLookupState::Error,
    };
    let lines = match resolved.status {
        ResolvedLyricsStatus::Synced | ResolvedLyricsStatus::Plain => resolved
            .document
            .lines
            .iter()
            .map(|line| {
                let (text, is_gap) = LocalLyrics::display_line_text(line);
                LyricsLineView {
                    time_seconds: if stage {
                        line.stage_time_seconds
                    } else {
                        line.time_seconds
                    },
                    text: text.to_owned(),
                    is_gap,
                    words: if projection == LyricsProjection::Native {
                        line.words
                            .iter()
                            .map(|word| LyricsWordView {
                                time_seconds: word.time_seconds,
                                text: word.text.clone(),
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    let stage_position =
        position_seconds.filter(|at| stage && state == LyricsLookupState::Synced && at.is_finite());
    let active_index = match stage_position {
        Some(at) => okp_core::lrc::stage_index(&resolved.document.lines, at),
        None => position_seconds.and_then(|pos| resolved.active_index(pos)),
    };
    let can_lookup_online = can_offer_online
        && matches!(
            resolved.status,
            ResolvedLyricsStatus::Missing
                | ResolvedLyricsStatus::Cancelled
                | ResolvedLyricsStatus::NotFound
                | ResolvedLyricsStatus::Timeout
                | ResolvedLyricsStatus::Error
        );

    let (message, detail) = match resolved.status {
        ResolvedLyricsStatus::Missing => {
            let detail = if private_session {
                LYRICS_PRIVATE_SESSION_DETAIL
            } else if has_metadata {
                LYRICS_MISSING_DETAIL_LOCAL_AND_ONLINE
            } else {
                LYRICS_MISSING_DETAIL_LOCAL_ONLY
            };
            let msg = if private_session {
                LYRICS_PRIVATE_SESSION_MESSAGE
            } else {
                resolved
                    .message
                    .unwrap_or(okp_core::lyrics::LYRICS_EMPTY_MESSAGE)
            };
            (Some(msg.to_owned()), Some(detail.to_owned()))
        }
        ResolvedLyricsStatus::Cancelled => {
            let detail = if private_session {
                LYRICS_PRIVATE_SESSION_DETAIL
            } else if has_metadata {
                resolved
                    .detail
                    .unwrap_or(LYRICS_MISSING_DETAIL_LOCAL_AND_ONLINE)
            } else {
                LYRICS_MISSING_METADATA_DETAIL
            };
            (resolved.message.map(str::to_owned), Some(detail.to_owned()))
        }
        _ => (
            resolved.message.map(str::to_owned),
            resolved.detail.map(str::to_owned),
        ),
    };

    LyricsLookupView {
        source,
        generation: session.generation,
        header: resolved.header().to_owned(),
        state,
        origin: resolved.origin.into(),
        message,
        detail,
        lines,
        active_index,
        stage: stage_position
            .map(|at| okp_core::lrc::stage_cues(&resolved.document, at))
            .unwrap_or_default(),
        practice: None,
        lookup_in_flight: false,
        can_lookup_online,
        private_session,
    }
}

/// Helper kept so existing tests can also exercise pure sidecar loading directly.
#[allow(dead_code)]
fn _keep_load_sidecar_import(path: &Path) -> LocalLyrics {
    load_sidecar(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SourceKind;
    use okp_core::lrc;
    use okp_core::lrclib::{
        HttpFetchError, HttpResponse, LYRICS_INSTRUMENTAL_MESSAGE, LYRICS_NOT_FOUND_MESSAGE,
        LYRICS_TIMEOUT_MESSAGE,
    };
    use std::fs;
    use std::sync::Condvar;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    fn local_source(path: &Path) -> MediaSource {
        MediaSource {
            kind: SourceKind::Local,
            location: path.to_string_lossy().into_owned(),
            path_bytes: None,
        }
    }

    fn tagged(title: &str, artist: &str, album: &str) -> AudioMetadata {
        AudioMetadata {
            title: Some(title.to_owned()),
            artist: Some(artist.to_owned()),
            album: Some(album.to_owned()),
        }
    }

    fn untagged() -> AudioMetadata {
        AudioMetadata {
            title: None,
            artist: None,
            album: None,
        }
    }

    fn wait_for_poll(lyrics: &mut SessionLyrics) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if lyrics.poll() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for background lyrics load");
    }

    #[test]
    fn loads_synced_plain_missing_and_invalid_sidecars_and_computes_active_index() {
        let dir = okp_test_fixtures::unique_temp_dir("okp-session-lyrics");

        let synced_path = dir.path().join("track-a.mp3");
        fs::write(&synced_path, b"audio").unwrap();
        fs::write(
            dir.path().join("track-a.lrc"),
            "[00:01.00]Line one\n[00:03.50]\n[00:05.00]Line three\n",
        )
        .unwrap();

        let plain_path = dir.path().join("track-b.mp3");
        fs::write(&plain_path, b"audio").unwrap();
        fs::write(dir.path().join("track-b.lrc"), "Plain one\nPlain two\n").unwrap();

        let invalid_path = dir.path().join("track-c.mp3");
        fs::write(&invalid_path, b"audio").unwrap();
        fs::write(dir.path().join("track-c.lrc"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

        let missing_path = dir.path().join("track-d.mp3");
        fs::write(&missing_path, b"audio").unwrap();

        let mut lyrics = SessionLyrics::new(Arc::new(|| {}), Some(dir.path().join("cache")), None);
        assert_eq!(lyrics.view(Some(0.0)).state, LyricsState::Unavailable);

        // Synced track
        lyrics.begin_source();
        let src_a = local_source(&synced_path);
        let meta = untagged();
        assert!(lyrics.observe(Some(&src_a), Some(&meta), Some(30.0), false));
        assert_eq!(lyrics.view(Some(2.0)).state, LyricsState::Loading);
        wait_for_poll(&mut lyrics);

        let before = lyrics.view(Some(0.5));
        assert_eq!(before.state, LyricsState::Synced);
        assert_eq!(before.source.as_ref(), Some(&src_a));
        assert_eq!(before.header, "LYRICS");
        assert_eq!(before.lines.len(), 3);
        assert_eq!(before.active_index, None);
        assert!(before.lines[1].is_gap);
        assert_eq!(before.lines[1].text, "♪");

        assert_eq!(lyrics.view(Some(1.5)).active_index, Some(0));
        assert_eq!(lyrics.view(Some(4.0)).active_index, Some(1));
        assert_eq!(lyrics.view(Some(6.0)).active_index, Some(2));
        assert_eq!(lyrics.view(Some(1.2)).active_index, Some(0));

        // Switch to plain track: immediately drops Track A before Track B finishes.
        lyrics.begin_source();
        let cleared = lyrics.view(Some(1.2));
        assert_eq!(cleared.state, LyricsState::Unavailable);
        assert!(cleared.lines.is_empty());

        let src_b = local_source(&plain_path);
        assert!(lyrics.observe(Some(&src_b), Some(&meta), Some(30.0), false));
        wait_for_poll(&mut lyrics);
        let plain = lyrics.view(Some(2.0));
        assert_eq!(plain.state, LyricsState::Plain);
        assert_eq!(plain.header, "LYRICS · NOT SYNCED");
        assert_eq!(plain.active_index, None);
        assert_eq!(plain.lines.len(), 2);

        // Invalid sidecar track.
        lyrics.begin_source();
        let src_c = local_source(&invalid_path);
        assert!(lyrics.observe(Some(&src_c), Some(&meta), Some(30.0), false));
        wait_for_poll(&mut lyrics);
        let invalid = lyrics.view(Some(2.0));
        assert_eq!(invalid.state, LyricsState::Invalid);
        assert!(invalid.lines.is_empty());
        assert_eq!(
            invalid.message.as_deref(),
            Some(okp_core::lyrics::LYRICS_INVALID_MESSAGE)
        );

        // Missing sidecar track.
        lyrics.begin_source();
        let src_d = local_source(&missing_path);
        assert!(lyrics.observe(Some(&src_d), Some(&meta), Some(30.0), false));
        wait_for_poll(&mut lyrics);
        let missing = lyrics.view(Some(2.0));
        assert_eq!(missing.state, LyricsState::Missing);
        assert!(missing.lines.is_empty());
        assert_eq!(
            missing.message.as_deref(),
            Some(okp_core::lyrics::LYRICS_EMPTY_MESSAGE)
        );

        // Video or non-audio clears to Unavailable.
        assert!(lyrics.observe(Some(&src_a), None, Some(30.0), false));
        assert_eq!(lyrics.view(Some(2.0)).state, LyricsState::Unavailable);
    }

    #[test]
    fn on_demand_lookup_caches_cancels_respects_privacy_and_drops_stale_track() {
        struct MockTransport {
            calls: AtomicUsize,
            slow_entered: (Mutex<bool>, Condvar),
            slow_release: (Mutex<bool>, Condvar),
        }

        impl LrcLibTransport for MockTransport {
            fn get(
                &self,
                url: &str,
                _user_agent: &str,
                _timeout: Duration,
                _cancel: &AtomicBool,
            ) -> Result<HttpResponse, HttpFetchError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if url.contains("Slow%20Signal") {
                    let (lock, cv) = &self.slow_entered;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                    let (rel_lock, rel_cv) = &self.slow_release;
                    let mut released = rel_lock.lock().unwrap();
                    while !*released {
                        released = rel_cv.wait(released).unwrap();
                    }
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&serde_json::json!({
                            "syncedLyrics": "[00:01.00]Stale slow lyrics"
                        }))
                        .unwrap(),
                    });
                }
                if url.contains("Midnight%20Echo") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&serde_json::json!({
                            "syncedLyrics": "[00:01.00]Online synced line 1\n[00:04.00]Online synced line 2"
                        }))
                        .unwrap(),
                    });
                }
                if url.contains("Glass%20Horizon") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: serde_json::to_vec(&serde_json::json!({
                            "instrumental": true
                        }))
                        .unwrap(),
                    });
                }
                if url.contains("Stalled%20Relay") {
                    return Err(HttpFetchError::Timeout);
                }
                if url.contains("/api/search") {
                    return Ok(HttpResponse {
                        status: 200,
                        body: b"[]".to_vec(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    body: b"{}".to_vec(),
                })
            }
        }

        let dir = okp_test_fixtures::unique_temp_dir("okp-session-lrclib");
        let cache_dir = dir.path().join("cache");
        let transport = Arc::new(MockTransport {
            calls: AtomicUsize::new(0),
            slow_entered: (Mutex::new(false), Condvar::new()),
            slow_release: (Mutex::new(false), Condvar::new()),
        });
        let loader = Arc::new(HostLyricsLoader {
            transport: transport.clone(),
        });
        let mut lyrics = SessionLyrics::with_loader(
            Arc::new(|| {}),
            Some(cache_dir.clone()),
            Some("http://127.0.0.1:9999".to_owned()),
            loader,
        );

        // 1. Opening a tagged audio track with no sidecar makes ZERO network calls (on-demand).
        let slow_src = local_source(&dir.path().join("slow.mp3"));
        let slow_meta = tagged("Slow Signal", "Fixture Band", "Album");
        lyrics.begin_source();
        assert!(lyrics.observe(Some(&slow_src), Some(&slow_meta), Some(30.0), false));
        wait_for_poll(&mut lyrics);
        let initial = lyrics.lookup_view(Some(0.0));
        assert_eq!(initial.state, LyricsLookupState::Missing);
        assert!(initial.can_lookup_online);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

        // 2. Request online lookup -> LoadingOnline -> cancel on track switch!
        let (reply, changed) = lyrics.dispatch(&LyricsAction::Lookup {});
        assert_eq!(reply, DispatchResult::Applied {});
        assert!(changed);
        assert_eq!(
            lyrics.lookup_view(Some(0.0)).state,
            LyricsLookupState::Loading
        );
        assert!(lyrics.lookup_view(Some(0.0)).lookup_in_flight);
        {
            let (lock, cv) = &transport.slow_entered;
            let mut entered = lock.lock().unwrap();
            while !*entered {
                entered = cv.wait(entered).unwrap();
            }
        }

        // Switch to Midnight Echo while Slow Signal is still in flight.
        let synced_src = local_source(&dir.path().join("synced.mp3"));
        let synced_meta = tagged("Midnight Echo", "Fixture Band", "Album");
        lyrics.begin_source();
        assert!(lyrics.observe(Some(&synced_src), Some(&synced_meta), Some(30.0), false));
        wait_for_poll(&mut lyrics);
        assert_eq!(
            lyrics.lookup_view(Some(0.0)).state,
            LyricsLookupState::Missing
        );

        // Release Slow Signal's late response and confirm it is dropped.
        {
            let (lock, cv) = &transport.slow_release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        thread::sleep(Duration::from_millis(40));
        assert!(!lyrics.poll());
        assert_eq!(
            lyrics.lookup_view(Some(0.0)).source.as_ref(),
            Some(&synced_src)
        );
        assert_eq!(
            lyrics.lookup_view(Some(0.0)).state,
            LyricsLookupState::Missing
        );

        // 3. Explicit lookup on Midnight Echo succeeds and caches.
        let calls_before = transport.calls.load(Ordering::SeqCst);
        let (reply, changed) = lyrics.dispatch(&LyricsAction::Lookup {});
        assert_eq!(reply, DispatchResult::Applied {});
        assert!(changed);
        wait_for_poll(&mut lyrics);
        let found = lyrics.lookup_view(Some(4.5));
        assert_eq!(found.state, LyricsLookupState::Synced);
        assert_eq!(found.origin, LyricsSourceKind::LrclibExact);
        assert_eq!(found.active_index, Some(1));
        assert_eq!(transport.calls.load(Ordering::SeqCst), calls_before + 1);

        // 4. Instrumental track.
        let inst_src = local_source(&dir.path().join("inst.mp3"));
        let inst_meta = tagged("Glass Horizon", "Fixture Band", "Album");
        lyrics.begin_source();
        lyrics.observe(Some(&inst_src), Some(&inst_meta), Some(30.0), false);
        wait_for_poll(&mut lyrics);
        assert_eq!(
            lyrics.dispatch(&LyricsAction::Lookup {}).0,
            DispatchResult::Applied {}
        );
        wait_for_poll(&mut lyrics);
        let inst = lyrics.lookup_view(Some(0.0));
        assert_eq!(inst.state, LyricsLookupState::Instrumental);
        assert_eq!(inst.message.as_deref(), Some(LYRICS_INSTRUMENTAL_MESSAGE));
        assert!(!inst.can_lookup_online);

        // 5. Miss & Timeout states.
        let miss_src = local_source(&dir.path().join("miss.mp3"));
        let miss_meta = tagged("Lost Transmission", "Fixture Band", "Album");
        lyrics.begin_source();
        lyrics.observe(Some(&miss_src), Some(&miss_meta), Some(30.0), false);
        wait_for_poll(&mut lyrics);
        lyrics.dispatch(&LyricsAction::Lookup {});
        wait_for_poll(&mut lyrics);
        let miss = lyrics.lookup_view(Some(0.0));
        assert_eq!(miss.state, LyricsLookupState::NotFound);
        assert_eq!(miss.message.as_deref(), Some(LYRICS_NOT_FOUND_MESSAGE));
        assert!(miss.can_lookup_online);

        let timeout_src = local_source(&dir.path().join("timeout.mp3"));
        let timeout_meta = tagged("Stalled Relay", "Fixture Band", "Album");
        lyrics.begin_source();
        lyrics.observe(Some(&timeout_src), Some(&timeout_meta), Some(30.0), false);
        wait_for_poll(&mut lyrics);
        lyrics.dispatch(&LyricsAction::Lookup {});
        wait_for_poll(&mut lyrics);
        let timed_out = lyrics.lookup_view(Some(0.0));
        assert_eq!(timed_out.state, LyricsLookupState::Error);
        assert_eq!(timed_out.message.as_deref(), Some(LYRICS_TIMEOUT_MESSAGE));
        assert!(timed_out.can_lookup_online);

        // 6. Reopen Midnight Echo -> instant disk cache hit, ZERO new HTTP calls!
        let calls_before_cache = transport.calls.load(Ordering::SeqCst);
        lyrics.begin_source();
        lyrics.observe(Some(&synced_src), Some(&synced_meta), Some(30.0), false);
        wait_for_poll(&mut lyrics);
        let cached = lyrics.lookup_view(Some(1.5));
        assert_eq!(cached.state, LyricsLookupState::Synced);
        assert_eq!(cached.origin, LyricsSourceKind::Cache);
        assert_eq!(cached.active_index, Some(0));
        assert_eq!(transport.calls.load(Ordering::SeqCst), calls_before_cache);

        // 7. Private Session suppresses online lookup completely.
        lyrics.begin_source();
        lyrics.observe(Some(&miss_src), Some(&miss_meta), Some(30.0), true);
        wait_for_poll(&mut lyrics);
        let priv_view = lyrics.lookup_view(Some(0.0));
        assert!(priv_view.private_session);
        assert!(!priv_view.can_lookup_online);
        let (priv_reply, _) = lyrics.dispatch(&LyricsAction::Lookup {});
        assert!(matches!(
            priv_reply,
            DispatchResult::Rejected {
                reason: RejectReason::Unavailable,
                ..
            }
        ));
        assert_eq!(transport.calls.load(Ordering::SeqCst), calls_before_cache);
    }

    /// A superseded worker that finishes after the current one (it passed its last
    /// cancellation check just before the switch) must not wipe the current result.
    #[test]
    fn a_late_stale_result_never_hides_the_current_tracks_result() {
        struct Never;
        impl LyricsLoader for Never {
            fn load_local(
                &self,
                _path: Option<&Path>,
                _metadata: &LyricsMetadata,
                _cache_root: Option<&Path>,
            ) -> ResolvedLyrics {
                // The test delivers results itself; this worker's result arrives last
                // and belongs to no current request.
                ResolvedLyrics::missing()
            }

            fn load_online(
                &self,
                _path: Option<&Path>,
                _metadata: &LyricsMetadata,
                _cache_root: Option<&Path>,
                _config: &LrcLibConfig,
                _policy: LyricsLookupPolicy,
                _cancel: &AtomicBool,
            ) -> ResolvedLyrics {
                ResolvedLyrics::missing()
            }
        }

        let mut lyrics = SessionLyrics::with_loader(Arc::new(|| {}), None, None, Arc::new(Never));
        let src_b = MediaSource {
            kind: SourceKind::Local,
            location: "/music/b.mp3".to_owned(),
            path_bytes: None,
        };
        let meta = untagged();
        lyrics.observe(Some(&src_b), Some(&meta), Some(20.0), false);
        // Let the real worker's own result land and drain it, so only the scripted
        // arrivals below remain.
        std::thread::sleep(std::time::Duration::from_millis(50));
        lyrics.inbox.lock().unwrap().clear();
        let current = FinishedLoad {
            generation: lyrics.generation,
            request_id: lyrics.request_id,
            source: src_b.clone(),
            lyrics: ResolvedLyrics::from_local(LocalLyrics::from_document(lrc::parse(Some(
                "[00:01.00]Track B",
            )))),
        };
        let stale = FinishedLoad {
            generation: lyrics.generation.wrapping_sub(1),
            request_id: lyrics.request_id.wrapping_sub(1),
            source: MediaSource {
                kind: SourceKind::Local,
                location: "/music/a.mp3".to_owned(),
                path_bytes: None,
            },
            lyrics: ResolvedLyrics::from_local(LocalLyrics::from_document(lrc::parse(Some(
                "[00:01.00]Track A",
            )))),
        };
        {
            let mut inbox = lyrics.inbox.lock().unwrap();
            inbox.push(current);
            inbox.push(stale);
        }
        assert!(lyrics.poll());
        let view = lyrics.view(Some(2.0));
        assert_eq!(view.state, LyricsState::Synced);
        assert_eq!(view.lines[0].text, "Track B");
    }

    #[test]
    fn slow_previous_track_load_never_overwrites_a_newer_track() {
        struct GateLoader {
            entered: (Mutex<bool>, Condvar),
            release: (Mutex<bool>, Condvar),
        }

        impl LyricsLoader for GateLoader {
            fn load_local(
                &self,
                path: Option<&Path>,
                _metadata: &LyricsMetadata,
                _cache_root: Option<&Path>,
            ) -> ResolvedLyrics {
                if path.is_some_and(|p| p.ends_with("slow-a.mp3")) {
                    let (lock, cv) = &self.entered;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                    let (rel_lock, rel_cv) = &self.release;
                    let mut released = rel_lock.lock().unwrap();
                    while !*released {
                        released = rel_cv.wait(released).unwrap();
                    }
                    return ResolvedLyrics::from_local(LocalLyrics::from_document(lrc::parse(
                        Some("[00:01.00]Stale track A"),
                    )));
                }
                ResolvedLyrics::missing()
            }

            fn load_online(
                &self,
                _path: Option<&Path>,
                _metadata: &LyricsMetadata,
                _cache_root: Option<&Path>,
                _config: &LrcLibConfig,
                _policy: LyricsLookupPolicy,
                _cancel: &AtomicBool,
            ) -> ResolvedLyrics {
                ResolvedLyrics::missing()
            }
        }

        let loader = Arc::new(GateLoader {
            entered: (Mutex::new(false), Condvar::new()),
            release: (Mutex::new(false), Condvar::new()),
        });
        let mut lyrics = SessionLyrics::with_loader(Arc::new(|| {}), None, None, loader.clone());

        lyrics.begin_source();
        let src_a = MediaSource {
            kind: SourceKind::Local,
            location: "/music/slow-a.mp3".to_owned(),
            path_bytes: None,
        };
        let meta = untagged();
        assert!(lyrics.observe(Some(&src_a), Some(&meta), Some(20.0), false));
        {
            let (lock, cv) = &loader.entered;
            let mut entered = lock.lock().unwrap();
            while !*entered {
                entered = cv.wait(entered).unwrap();
            }
        }

        lyrics.begin_source();
        let src_b = MediaSource {
            kind: SourceKind::Local,
            location: "/music/fast-b.mp3".to_owned(),
            path_bytes: None,
        };
        assert!(lyrics.observe(Some(&src_b), Some(&meta), Some(20.0), false));
        wait_for_poll(&mut lyrics);
        assert_eq!(lyrics.view(Some(2.0)).state, LyricsState::Missing);
        assert_eq!(lyrics.view(Some(2.0)).source.as_ref(), Some(&src_b));

        {
            let (lock, cv) = &loader.release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        thread::sleep(Duration::from_millis(40));
        assert!(!lyrics.poll(), "stale Track A completion must be dropped");

        let view = lyrics.view(Some(2.0));
        assert_eq!(view.source.as_ref(), Some(&src_b));
        assert_eq!(view.state, LyricsState::Missing);
        assert!(view.lines.is_empty());
    }
}
