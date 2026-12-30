//! On-demand karaoke orchestration for [`crate::Session`].
//!
//! The service client, job runner and stem cache live in [`okp_core::karaoke`]. This module
//! owns the background worker, the stale-result guards, the playback mode (the file's own
//! audio or the instrumental stem, added to the same file as an external audio track so the
//! timeline, position, queue and history stay the file's), the vocal blend (the vocals stem
//! mixed over the instrumental through an mpv `lavfi-complex` graph of the same file), and the
//! [`KaraokeView`] projection shells render.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use okp_core::karaoke::{
    INSTRUMENTAL_TRACK_TITLE, KaraokeAudioGraph, KaraokeAuthMode, KaraokeCache, KaraokeConnection,
    KaraokeFailure, KaraokeJobRequest, KaraokeJobStatus, KaraokeProgress, KaraokeServiceConfig,
    KaraokeStems, KaraokeTokenEdit, KaraokeTransport, MAX_VOCAL_LEVEL, UreqKaraokeTransport,
    VOCALS_TRACK_TITLE, cache_key, check_service, normalize_service_url, run_job, token_hint,
};
use okp_core::lrclib::{LyricsOrigin, ResolvedLyrics, ResolvedLyricsStatus};
use serde::{Deserialize, Serialize};

use okp_core::player::{EngineTrack as Track, TrackKind};

use crate::answer::{DispatchResult, MediaSource, RejectReason, SourceKind};

/// Session commands for karaoke.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum KaraokeAction {
    /// Make karaoke for the current audio file: the cache, else a service job.
    Start {},
    /// Cancel a running job (the remote job is cancelled too).
    Cancel {},
    /// Play the file's own audio or the instrumental stem.
    SetMode { mode: KaraokeMode },
    /// Vocal blend level in percent (0 = pure instrumental, 100 = the vocals stem's own
    /// loudness), mixed over the instrumental in karaoke mode. One global level, saved to
    /// `settings.json` (`lyrics.karaoke_vocal_level`).
    SetVocalLevel { level: u8 },
    /// Override the service endpoint and token for this session (`None` = not set up).
    Configure {
        #[serde(default)]
        service_url: Option<String>,
        #[serde(default)]
        token: Option<String>,
    },
    /// Save the service URL (blank = not set up) and the token edit to `settings.json`
    /// (`lyrics.karaoke_service_url` / `lyrics.karaoke_service_token`) and use them at once.
    SaveService {
        service_url: String,
        token: KaraokeTokenEdit,
    },
    /// Test the configured service (`GET /me`, never an upload); the outcome arrives with
    /// `karaoke_changed` and is read with `Query::KaraokeService`.
    TestConnection {},
    /// Open `source` like `open` and start karaoke for it once it has loaded: from the
    /// cache if a result is available. History's "Open in Karaoke" never uploads.
    Open {
        source: MediaSource,
        #[serde(default)]
        resume_from: Option<f64>,
    },
}

/// Result of the last karaoke service connection test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeConnectionState {
    /// No service URL: karaoke is off.
    NotSetUp,
    /// Configured, not tested since the last change.
    Untested,
    Testing,
    Connected,
    Unreachable,
    Unauthorized,
    /// Something answered, but not like the karaoke service.
    Unexpected,
}

/// Karaoke service settings projection returned by `Query::KaraokeService`.
/// The token itself never leaves the core; only whether one is stored and its hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KaraokeServiceView {
    /// Normalized service URL in use; `None` when not set up.
    pub service_url: Option<String>,
    pub has_token: bool,
    /// The stored token masked to at most its last four characters.
    pub token_hint: Option<String>,
    pub connection: KaraokeConnectionState,
    /// How the service identified the caller, after a successful test.
    pub auth: Option<KaraokeAuthMode>,
    pub message: String,
    pub detail: Option<String>,
    pub can_test: bool,
}

/// Which audio plays while karaoke is ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeMode {
    #[default]
    Original,
    Instrumental,
}

/// Lifecycle of karaoke for the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeState {
    /// Nothing karaoke can work on (no local audio file).
    Unavailable,
    /// A local audio file is loaded; karaoke can start.
    Idle,
    /// Looking up the cache or preparing audio before anything is sent.
    Checking,
    Uploading,
    /// The service is working on the job.
    Processing,
    Downloading,
    Ready,
    Failed,
    Cancelled,
}

/// Karaoke projection returned by `Query::Karaoke`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KaraokeView {
    pub source: Option<MediaSource>,
    pub state: KaraokeState,
    pub mode: KaraokeMode,
    /// Headline: the stage while running, the outcome otherwise.
    pub message: Option<String>,
    /// Secondary line: the service's note or the failure detail.
    pub detail: Option<String>,
    /// 0...1 for the upload or the service's own percentage; `None` when unknown.
    pub progress: Option<f64>,
    pub can_start: bool,
    pub can_cancel: bool,
    pub has_lyrics: bool,
    pub has_vocals: bool,
    /// A service endpoint is configured (a cached result works without one).
    pub configured: bool,
    pub private_session: bool,
    /// Vocal blend level in percent (the global setting, kept when a file has no vocals).
    pub vocal_level: u8,
    /// The vocal level control acts now: karaoke is ready with a vocals stem and the
    /// instrumental plays.
    pub can_blend: bool,
    /// Why there is no vocal blend for this karaoke (no vocals stem); `None` otherwise.
    pub blend_note: Option<String>,
    /// The engine audio graph (mpv `lavfi-complex`) karaoke set for this file, if any.
    pub audio_graph: Option<String>,
}

/// Runs one job off the session thread; injectable so tests never touch the network.
pub(crate) trait KaraokeRunner: Send + Sync {
    fn run(
        &self,
        request: &KaraokeJobRequest<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(KaraokeProgress),
    ) -> Result<KaraokeStems, KaraokeFailure>;

    /// One connection test against the service.
    fn check(&self, config: &KaraokeServiceConfig, cancel: &AtomicBool) -> KaraokeConnection;
}

struct HostRunner {
    transport: Arc<dyn KaraokeTransport>,
}

impl KaraokeRunner for HostRunner {
    fn run(
        &self,
        request: &KaraokeJobRequest<'_>,
        cancel: &AtomicBool,
        progress: &dyn Fn(KaraokeProgress),
    ) -> Result<KaraokeStems, KaraokeFailure> {
        let sleep = |interval: Duration| {
            // Sleep in short steps so a cancel is noticed promptly.
            let steps = (interval.as_millis() / 100).max(1);
            for _ in 0..steps {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        };
        run_job(request, self.transport.as_ref(), cancel, &sleep, progress)
    }

    fn check(&self, config: &KaraokeServiceConfig, cancel: &AtomicBool) -> KaraokeConnection {
        check_service(config, self.transport.as_ref(), cancel)
    }
}

/// The connection test: idle with the last outcome, or running.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    Untested,
    Testing,
    Done(KaraokeConnection),
}

#[derive(Default)]
struct Inbox {
    request_id: u64,
    progress: Option<KaraokeProgress>,
    finished: Option<Result<Ready, KaraokeFailure>>,
}

/// A finished job: the cached stems and the lyrics parsed once, off the session thread.
#[derive(Debug, Clone, PartialEq)]
struct Ready {
    stems: KaraokeStems,
    lyrics: Option<ResolvedLyrics>,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Unavailable,
    Idle,
    Running(Option<KaraokeProgress>),
    Ready(Box<Ready>),
    Failed(KaraokeFailure),
}

/// Session-owned karaoke state and worker.
pub struct SessionKaraoke {
    source: Option<MediaSource>,
    title: Option<String>,
    phase: Phase,
    mode: KaraokeMode,
    /// Global vocal blend level, percent.
    vocal_level: u8,
    /// The mode and effective level last carried out on the engine for this file.
    applied: Option<Target>,
    /// The audio graph set on the engine for this file; once set, playback stays in a graph
    /// until the next file (see [`KaraokeAudioGraph`]).
    graph: Option<String>,
    /// External stem tracks already asked of the engine for this file.
    instrumental_added: bool,
    vocals_added: bool,
    /// The engine could not build a blend graph (its FFmpeg lacks a mixing filter); kept for
    /// the whole session, since the engine does not change while the app runs.
    blend_failed: Option<String>,
    /// The audio track that played before the instrumental took over.
    original_track: Option<i64>,
    private_session: bool,
    cache_dir: Option<PathBuf>,
    config: KaraokeServiceConfig,
    request_id: u64,
    cancel: Arc<AtomicBool>,
    inbox: Arc<Mutex<Inbox>>,
    waker: Arc<dyn Fn() + Send + Sync>,
    runner: Arc<dyn KaraokeRunner>,
    /// The lyrics handed to the lyrics panel are out of date.
    lyrics_dirty: bool,
    check: Check,
    check_id: u64,
    check_cancel: Arc<AtomicBool>,
    check_inbox: Arc<Mutex<(u64, Option<KaraokeConnection>)>>,
    /// Start karaoke once this file has loaded (`KaraokeAction::Open`); dropped by the
    /// next open or close.
    start_when_loaded: Option<MediaSource>,
    /// The FFmpeg a shell brings along; `None` looks for one on `PATH`.
    ffmpeg: Option<PathBuf>,
    workers: Arc<Workers>,
}

/// How many jobs still run, the cancelled ones that tell the service so included.
#[derive(Default)]
struct Workers {
    running: Mutex<usize>,
    finished: Condvar,
}

/// Counts one job for as long as it lives, a panic included.
struct Working(Arc<Workers>);

impl Working {
    fn begin(workers: &Arc<Workers>) -> Self {
        *lock(&workers.running) += 1;
        Self(Arc::clone(workers))
    }
}

/// A cancelled job that still has to tell the service, once the player closes.
pub struct KaraokeFarewell(Arc<Workers>);

impl KaraokeFarewell {
    /// Whether the service has been told and no unfinished file is left within `limit`.
    pub fn wait(&self, limit: Duration) -> bool {
        let running = lock(&self.0.running);
        let (running, _) = self
            .0
            .finished
            .wait_timeout_while(running, limit, |running| *running > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *running == 0
    }

    /// The wait on a thread of its own. `None` when there is no thread for it: closing goes on
    /// without.
    #[must_use]
    pub fn wait_aside(self, limit: Duration) -> Option<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("okp-karaoke-farewell".to_owned())
            .spawn(move || {
                self.wait(limit);
            })
            .ok()
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        *lock(&self.0.running) -= 1;
        self.0.finished.notify_all();
    }
}

impl SessionKaraoke {
    pub fn new(
        waker: Arc<dyn Fn() + Send + Sync>,
        cache_dir: Option<PathBuf>,
        service_url: Option<String>,
        token: Option<String>,
        vocal_level: u8,
    ) -> Self {
        let mut karaoke = Self::with_runner(
            waker,
            cache_dir,
            KaraokeServiceConfig::new(service_url.as_deref(), token.as_deref()),
            Arc::new(HostRunner {
                transport: Arc::new(UreqKaraokeTransport),
            }),
        );
        karaoke.vocal_level = vocal_level.min(MAX_VOCAL_LEVEL);
        karaoke
    }

    pub(crate) fn with_runner(
        waker: Arc<dyn Fn() + Send + Sync>,
        cache_dir: Option<PathBuf>,
        config: KaraokeServiceConfig,
        runner: Arc<dyn KaraokeRunner>,
    ) -> Self {
        Self {
            source: None,
            title: None,
            phase: Phase::Unavailable,
            mode: KaraokeMode::Original,
            vocal_level: 0,
            applied: None,
            graph: None,
            instrumental_added: false,
            vocals_added: false,
            blend_failed: None,
            original_track: None,
            private_session: false,
            cache_dir,
            config,
            request_id: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            inbox: Arc::new(Mutex::new(Inbox::default())),
            waker,
            runner,
            lyrics_dirty: false,
            check: Check::Untested,
            check_id: 0,
            check_cancel: Arc::new(AtomicBool::new(false)),
            check_inbox: Arc::new(Mutex::new((0, None))),
            start_when_loaded: None,
            ffmpeg: None,
            workers: Arc::default(),
        }
    }

    /// Prepare large uploads with this FFmpeg, not with one from `PATH`.
    pub fn set_ffmpeg(&mut self, ffmpeg: Option<PathBuf>) {
        self.ffmpeg = ffmpeg;
    }

    /// The player closes or is replaced by an update: cancel the job, and wait until the
    /// service has been told and no unfinished file is left. False when that took longer
    /// than `limit`; the end of the process then breaks the connection.
    pub fn shutdown(&mut self, limit: Duration) -> bool {
        self.shutdown_detached()
            .is_none_or(|farewell| farewell.wait(limit))
    }

    /// The same without the wait, which is what comes back. `None` when no job runs: then
    /// there is nothing to wait for.
    pub fn shutdown_detached(&mut self) -> Option<KaraokeFarewell> {
        self.dispatch(&KaraokeAction::Cancel {});
        (*lock(&self.workers.running) > 0).then(|| KaraokeFarewell(Arc::clone(&self.workers)))
    }

    /// The directory of the stems this file plays or can switch to.
    #[must_use]
    pub fn stems_in_use(&self) -> Option<PathBuf> {
        let Phase::Ready(ready) = &self.phase else {
            return None;
        };
        ready.stems.instrumental.parent().map(Path::to_owned)
    }

    /// The song whose karaoke is being made now. Its entry may be in the cache already,
    /// before [`Self::poll`] has heard of it.
    #[must_use]
    pub fn song_in_work(&self) -> Option<PathBuf> {
        match &self.phase {
            Phase::Running(_) => self.source.as_ref().and_then(MediaSource::local_path),
            _ => None,
        }
    }

    /// The lyrics file a ready job brought, for a shell that reads lyrics itself.
    #[must_use]
    pub fn lyrics_file(&self) -> Option<&Path> {
        match &self.phase {
            Phase::Ready(ready) => ready.lyrics.as_ref().and(ready.stems.lyrics.as_deref()),
            _ => None,
        }
    }

    /// Whether the engine does not play yet what the viewer has chosen: [`Self::plan`] waits
    /// for a track the engine has still to list.
    #[must_use]
    pub fn engine_pending(&self) -> bool {
        self.target(None)
            .is_some_and(|target| self.applied != Some(target))
    }

    /// What the engine should play. `None` until the stems are there.
    fn target(&self, guide: Option<u8>) -> Option<Target> {
        let Phase::Ready(ready) = &self.phase else {
            return None;
        };
        let level = if ready.stems.vocals.is_some() && self.blend_failed.is_none() {
            guide.unwrap_or(self.vocal_level).min(MAX_VOCAL_LEVEL)
        } else {
            0
        };
        Some(Target {
            mode: self.mode,
            level,
        })
    }

    /// A new open or close was accepted: drop the job, the result and the engine state, even
    /// when the same file is opened again (its external tracks are gone with the reload).
    pub fn begin_source(&mut self) -> bool {
        let changed = self.source.is_some() || self.phase != Phase::Unavailable;
        self.reset();
        self.source = None;
        self.phase = Phase::Unavailable;
        self.start_when_loaded = None;
        changed
    }

    /// The open was accepted; the next matching audio load may use cached stems.
    pub fn start_when_loaded(&mut self, source: MediaSource) {
        self.start_when_loaded = Some(source);
    }

    /// Reconcile with the loaded media. `audio_file` is true for a loaded local file without
    /// video. A different file drops any running job and any result.
    pub fn observe(
        &mut self,
        source: Option<&MediaSource>,
        audio_file: bool,
        title: Option<&str>,
        private_session: bool,
    ) -> bool {
        let changed = self.set_private(private_session);
        let next = source
            .filter(|source| audio_file && source.kind == SourceKind::Local)
            .cloned();
        self.title = title.map(str::to_owned);
        if next == self.source {
            return changed;
        }
        self.reset();
        self.phase = if next.is_some() {
            Phase::Idle
        } else {
            Phase::Unavailable
        };
        self.source = next;
        if let Some(source) = &self.source
            && self.start_when_loaded.as_ref() == Some(source)
        {
            self.start_when_loaded = None;
            self.start(source.clone(), JobAccess::CacheOnly);
        }
        true
    }

    /// Private Session toggled; returns whether the view changed.
    pub fn set_private(&mut self, private_session: bool) -> bool {
        let changed = self.private_session != private_session;
        self.private_session = private_session;
        if changed && private_session && matches!(self.phase, Phase::Running(_)) {
            self.dispatch(&KaraokeAction::Cancel {});
        }
        changed
    }

    fn reset(&mut self) {
        self.lyrics_dirty = true;
        self.request_id = self.request_id.wrapping_add(1);
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.mode = KaraokeMode::Original;
        self.applied = None;
        self.graph = None;
        self.instrumental_added = false;
        self.vocals_added = false;
        self.original_track = None;
    }

    pub fn dispatch(&mut self, action: &KaraokeAction) -> (DispatchResult, bool) {
        match action {
            KaraokeAction::Configure { service_url, token } => {
                if let Some(raw) = service_url
                    && let Err(message) = normalize_service_url(raw)
                {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::InvalidArgument,
                            message: message.to_owned(),
                        },
                        false,
                    );
                }
                self.set_config(KaraokeServiceConfig::new(
                    service_url.as_deref(),
                    token.as_deref(),
                ));
                (DispatchResult::Applied {}, true)
            }
            KaraokeAction::SaveService { service_url, token } => {
                if let Err(message) = normalize_service_url(service_url) {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::InvalidArgument,
                            message: message.to_owned(),
                        },
                        false,
                    );
                }
                let token = match token {
                    KaraokeTokenEdit::Keep {} => self.config.token.clone(),
                    KaraokeTokenEdit::Clear {} => None,
                    KaraokeTokenEdit::Set { token } => Some(token.clone()),
                };
                let config = KaraokeServiceConfig::new(Some(service_url), token.as_deref());
                if config == self.config {
                    return (DispatchResult::NoOp {}, false);
                }
                self.set_config(config);
                (DispatchResult::Applied {}, true)
            }
            // Carried out by the session: an open, then `start_when_loaded`.
            KaraokeAction::Open { .. } => (
                DispatchResult::Rejected {
                    reason: RejectReason::Malformed,
                    message: "Open in Karaoke is handled by the session".to_owned(),
                },
                false,
            ),
            KaraokeAction::TestConnection {} => {
                if self.check == Check::Testing {
                    return (DispatchResult::NoOp {}, false);
                }
                self.check_id = self.check_id.wrapping_add(1);
                if !self.config.is_configured() {
                    self.check = Check::Done(KaraokeConnection::NotSetUp);
                    return (DispatchResult::Applied {}, true);
                }
                self.check = if self.spawn_check() {
                    Check::Testing
                } else {
                    Check::Done(KaraokeConnection::Unexpected(
                        "Could not start the connection test".to_owned(),
                    ))
                };
                (DispatchResult::Applied {}, true)
            }
            KaraokeAction::Start {} => {
                let Some(source) = self.source.clone() else {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::NoActiveMedia,
                            message: "Karaoke needs a local audio file".to_owned(),
                        },
                        false,
                    );
                };
                match &self.phase {
                    Phase::Running(_) => return (DispatchResult::NoOp {}, false),
                    Phase::Ready(_) => {
                        if self.mode == KaraokeMode::Instrumental {
                            return (DispatchResult::NoOp {}, false);
                        }
                        self.mode = KaraokeMode::Instrumental;
                        return (DispatchResult::Applied {}, true);
                    }
                    _ => {}
                }
                let access = if self.private_session {
                    JobAccess::Private
                } else {
                    JobAccess::Service
                };
                self.start(source, access);
                (DispatchResult::Applied {}, true)
            }
            KaraokeAction::Cancel {} => {
                if !matches!(self.phase, Phase::Running(_)) {
                    return (DispatchResult::NoOp {}, false);
                }
                // The worker sees the flag, cancels the remote job and exits; its result is
                // stale by request id and never applied.
                self.cancel.store(true, Ordering::Release);
                self.request_id = self.request_id.wrapping_add(1);
                self.phase = Phase::Failed(KaraokeFailure::Cancelled);
                (DispatchResult::Applied {}, true)
            }
            KaraokeAction::SetMode { mode } => {
                if !matches!(self.phase, Phase::Ready(_)) {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::Unavailable,
                            message: "Karaoke is not ready for this file".to_owned(),
                        },
                        false,
                    );
                }
                if self.mode == *mode {
                    return (DispatchResult::NoOp {}, false);
                }
                self.mode = *mode;
                (DispatchResult::Applied {}, true)
            }
            KaraokeAction::SetVocalLevel { level } => {
                if *level > MAX_VOCAL_LEVEL {
                    return (
                        DispatchResult::Rejected {
                            reason: RejectReason::InvalidArgument,
                            message: "The vocal level is a percentage from 0 to 100".to_owned(),
                        },
                        false,
                    );
                }
                if self.vocal_level == *level {
                    return (DispatchResult::NoOp {}, false);
                }
                self.vocal_level = *level;
                (DispatchResult::Applied {}, true)
            }
        }
    }

    /// Use a new endpoint: any running test is stale and the last outcome no longer applies.
    fn set_config(&mut self, config: KaraokeServiceConfig) {
        self.config = config;
        self.check_cancel.store(true, Ordering::Release);
        self.check_cancel = Arc::new(AtomicBool::new(false));
        self.check_id = self.check_id.wrapping_add(1);
        self.check = Check::Untested;
    }

    fn spawn_check(&self) -> bool {
        let check_id = self.check_id;
        let config = self.config.clone();
        let cancel = Arc::clone(&self.check_cancel);
        let inbox = Arc::clone(&self.check_inbox);
        let waker = Arc::clone(&self.waker);
        let runner = Arc::clone(&self.runner);
        *lock(&inbox) = (check_id, None);
        thread::Builder::new()
            .name("okp-session-karaoke-check".to_owned())
            .spawn(move || {
                let outcome = runner.check(&config, &cancel);
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let mut slot = lock(&inbox);
                if slot.0 == check_id {
                    slot.1 = Some(outcome);
                    drop(slot);
                    waker();
                }
            })
            .is_ok()
    }

    fn poll_check(&mut self) -> bool {
        if self.check != Check::Testing {
            return false;
        }
        let outcome = {
            let mut inbox = lock(&self.check_inbox);
            if inbox.0 != self.check_id {
                return false;
            }
            inbox.1.take()
        };
        match outcome {
            Some(outcome) => {
                self.check = Check::Done(outcome);
                true
            }
            None => false,
        }
    }

    /// Settings -> Integration projection of the service endpoint and the last test.
    #[must_use]
    pub fn service_view(&self) -> KaraokeServiceView {
        let has_token = self.config.token.is_some();
        let mut view = KaraokeServiceView {
            service_url: self.config.base_url.clone(),
            has_token,
            token_hint: self.config.token.as_deref().map(token_hint),
            connection: KaraokeConnectionState::Untested,
            auth: None,
            message: "Not tested yet".to_owned(),
            detail: None,
            can_test: self.check != Check::Testing,
        };
        let outcome = match &self.check {
            _ if !self.config.is_configured() => Some(KaraokeConnection::NotSetUp),
            Check::Untested => None,
            Check::Testing => {
                view.connection = KaraokeConnectionState::Testing;
                view.message = "Testing the connection…".to_owned();
                None
            }
            Check::Done(outcome) => Some(outcome.clone()),
        };
        if let Some(outcome) = outcome {
            view.connection = match &outcome {
                KaraokeConnection::NotSetUp => KaraokeConnectionState::NotSetUp,
                KaraokeConnection::Connected { auth } => {
                    view.auth = Some(*auth);
                    KaraokeConnectionState::Connected
                }
                KaraokeConnection::Unreachable(_) => KaraokeConnectionState::Unreachable,
                KaraokeConnection::Unauthorized => KaraokeConnectionState::Unauthorized,
                KaraokeConnection::Unexpected(_) => KaraokeConnectionState::Unexpected,
            };
            view.message = outcome.message();
            view.detail = outcome.detail(has_token);
        }
        view
    }

    fn start(&mut self, source: MediaSource, access: JobAccess) {
        self.request_id = self.request_id.wrapping_add(1);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.phase = if self.spawn(source, access) {
            Phase::Running(None)
        } else {
            Phase::Failed(KaraokeFailure::Io(
                "Could not start the karaoke worker".to_owned(),
            ))
        };
    }

    fn spawn(&self, source: MediaSource, access: JobAccess) -> bool {
        let Some(cache_dir) = self.cache_dir.clone() else {
            return false;
        };
        let request_id = self.request_id;
        let media = source
            .local_path()
            .unwrap_or_else(|| PathBuf::from(&source.location));
        let title = self.title.clone().or_else(|| {
            media
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        });
        let config = self.config.clone();
        let cancel = Arc::clone(&self.cancel);
        let inbox = Arc::clone(&self.inbox);
        let waker = Arc::clone(&self.waker);
        let runner = Arc::clone(&self.runner);
        let ffmpeg = self.ffmpeg.clone();
        let working = Working::begin(&self.workers);
        {
            let mut inbox = lock(&inbox);
            *inbox = Inbox {
                request_id,
                ..Inbox::default()
            };
        }
        thread::Builder::new()
            .name("okp-session-karaoke".to_owned())
            .spawn(move || {
                let _working = working;
                let result = run_worker(
                    &media,
                    title.as_deref(),
                    &config,
                    &cache_dir,
                    ffmpeg.as_deref(),
                    access,
                    |request| {
                        runner.run(request, &cancel, &|progress| {
                            let mut slot = lock(&inbox);
                            if slot.request_id == request_id {
                                slot.progress = Some(progress);
                                drop(slot);
                                waker();
                            }
                        })
                    },
                );
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let mut slot = lock(&inbox);
                if slot.request_id == request_id {
                    slot.finished = Some(result);
                    drop(slot);
                    waker();
                }
            })
            .is_ok()
    }

    /// Take worker progress and results. Returns whether the view changed.
    pub fn poll(&mut self) -> bool {
        let checked = self.poll_check();
        self.poll_job() || checked
    }

    fn poll_job(&mut self) -> bool {
        if !matches!(self.phase, Phase::Running(_)) {
            return false;
        }
        let (progress, finished) = {
            let mut inbox = lock(&self.inbox);
            if inbox.request_id != self.request_id {
                return false;
            }
            (inbox.progress.take(), inbox.finished.take())
        };
        if let Some(finished) = finished {
            self.phase = match finished {
                Ok(ready) => {
                    self.mode = KaraokeMode::Instrumental;
                    self.lyrics_dirty = true;
                    Phase::Ready(Box::new(ready))
                }
                Err(failure) => Phase::Failed(failure),
            };
            return true;
        }
        if let Some(progress) = progress {
            self.phase = Phase::Running(Some(progress));
            return true;
        }
        false
    }

    /// The lyrics a ready job brought, for the lyrics panel, once each time they change:
    /// `(source, lyrics)`, where `None` lyrics drop any earlier karaoke sheet.
    pub fn take_lyrics(&mut self) -> Option<(Option<MediaSource>, Option<ResolvedLyrics>)> {
        if !std::mem::take(&mut self.lyrics_dirty) {
            return None;
        }
        let lyrics = match &self.phase {
            Phase::Ready(ready) => ready.lyrics.clone(),
            _ => None,
        };
        Some((self.source.clone(), lyrics))
    }

    /// The engine could not build the blend graph it was given. The audio that played before
    /// keeps playing (the graph never took over), so karaoke forgets the graph, turns the blend
    /// off for the session and plans the plain track switch again. Returns whether the view
    /// changed.
    pub fn graph_failed(&mut self, message: &str) -> bool {
        if self.graph.is_none() || self.blend_failed.is_some() {
            return false;
        }
        self.blend_failed = Some(message.to_owned());
        self.graph = None;
        self.applied = None;
        true
    }

    /// The engine steps that bring playback to the requested mode and vocal level, given the
    /// observed tracks. Each step is planned once per change, so a slow track list never
    /// repeats one; a step that needs a track the engine has not listed yet waits for it.
    ///
    /// Without a vocal blend the instrumental is a plain audio track switch (no graph). The
    /// first blend above 0 moves the file into an audio graph, and the file stays there until
    /// it is reloaded: the original and the bare instrumental then play as one-input graphs.
    pub fn plan(&mut self, tracks: &[Track]) -> Option<EngineStep> {
        self.plan_with_guide(tracks, None)
    }

    /// A rehearsal can override the level for this pass only. Never save this
    /// override as a user preference or substitute the main volume for a stem.
    pub(crate) fn plan_with_guide(
        &mut self,
        tracks: &[Track],
        guide: Option<u8>,
    ) -> Option<EngineStep> {
        let target = self.target(guide)?;
        let level = target.level;
        let Phase::Ready(ready) = &self.phase else {
            return None;
        };
        let stems = &ready.stems;
        if self.applied == Some(target) {
            return None;
        }
        let stem_track = |title: &str| {
            tracks.iter().find(|track| {
                track.kind == TrackKind::Audio
                    && track.external
                    && track.title.as_deref() == Some(title)
            })
        };
        let is_instrumental = |track: &&Track| {
            track.kind == TrackKind::Audio
                && track.external
                && track.title.as_deref() == Some(INSTRUMENTAL_TRACK_TITLE)
        };
        let instrumental = stem_track(INSTRUMENTAL_TRACK_TITLE);
        let current = tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio && track.selected);
        let file_track = || {
            tracks
                .iter()
                .find(|track| track.kind == TrackKind::Audio && !track.external)
                .map(|track| track.id)
        };
        let blend = self.mode == KaraokeMode::Instrumental && level > 0;
        if !blend && self.graph.is_none() {
            let step = match self.mode {
                KaraokeMode::Instrumental => {
                    if let Some(current) = current
                        && !is_instrumental(&current)
                    {
                        self.original_track = Some(current.id);
                    }
                    match instrumental {
                        Some(track) if track.selected => None,
                        Some(track) => Some(EngineStep::SelectAudio(Some(track.id))),
                        None => {
                            self.instrumental_added = true;
                            Some(EngineStep::AddInstrumental(stems.instrumental.clone()))
                        }
                    }
                }
                KaraokeMode::Original => match instrumental {
                    Some(track) if track.selected => Some(EngineStep::SelectAudio(
                        self.original_track.or_else(file_track),
                    )),
                    _ => None,
                },
            };
            self.applied = Some(target);
            return step;
        }
        if self.graph.is_none()
            && let Some(current) = current
            && !current.external
        {
            self.original_track = Some(current.id);
        }
        let graph = match self.mode {
            KaraokeMode::Original => match self.original_track.or_else(file_track) {
                Some(track) => KaraokeAudioGraph::Single { track },
                None => {
                    self.applied = Some(target);
                    return None;
                }
            },
            KaraokeMode::Instrumental => {
                let Some(instrumental) = instrumental else {
                    if self.instrumental_added {
                        return None;
                    }
                    self.instrumental_added = true;
                    return Some(EngineStep::AddInstrumental(stems.instrumental.clone()));
                };
                if level == 0 {
                    KaraokeAudioGraph::Single {
                        track: instrumental.id,
                    }
                } else {
                    let Some(vocals) = stem_track(VOCALS_TRACK_TITLE) else {
                        if self.vocals_added {
                            return None;
                        }
                        self.vocals_added = true;
                        return stems.vocals.clone().map(EngineStep::AddVocals);
                    };
                    KaraokeAudioGraph::Blend {
                        instrumental: instrumental.id,
                        vocals: vocals.id,
                        level,
                    }
                }
            }
        }
        .lavfi();
        self.applied = Some(target);
        if self.graph.as_deref() == Some(graph.as_str()) {
            return None;
        }
        self.graph = Some(graph.clone());
        Some(EngineStep::SetGraph(graph))
    }

    #[must_use]
    pub fn view(&self) -> KaraokeView {
        let configured = self.config.is_configured();
        let mut view = KaraokeView {
            source: self.source.clone(),
            state: KaraokeState::Unavailable,
            mode: self.mode,
            message: None,
            detail: None,
            progress: None,
            can_start: false,
            can_cancel: false,
            has_lyrics: false,
            has_vocals: false,
            configured,
            private_session: self.private_session,
            vocal_level: self.vocal_level,
            can_blend: false,
            blend_note: None,
            audio_graph: self.graph.clone(),
        };
        match &self.phase {
            Phase::Unavailable => {}
            Phase::Idle => {
                view.state = KaraokeState::Idle;
                view.can_start = true;
                if self.private_session {
                    view.detail = Some("Private Session: only cached karaoke can play".to_owned());
                } else if !configured {
                    view.detail = KaraokeFailure::NotConfigured.detail();
                }
            }
            Phase::Running(progress) => {
                view.can_cancel = true;
                match progress {
                    None => {
                        view.state = KaraokeState::Checking;
                        view.message = Some("Preparing karaoke".to_owned());
                    }
                    Some(KaraokeProgress::PreparingAudio) => {
                        view.state = KaraokeState::Checking;
                        view.message = Some("Preparing a smaller audio copy".to_owned());
                    }
                    Some(KaraokeProgress::Uploading { sent, total }) => {
                        view.state = KaraokeState::Uploading;
                        view.message = Some("Uploading to the karaoke service".to_owned());
                        view.progress = (*total > 0).then(|| *sent as f64 / *total as f64);
                    }
                    Some(KaraokeProgress::Processing {
                        status,
                        percent,
                        note,
                        ..
                    }) => {
                        view.state = KaraokeState::Processing;
                        view.message = Some(status.label().to_owned());
                        view.detail = note.clone();
                        view.progress = percent
                            .filter(|_| *status != KaraokeJobStatus::Queued)
                            .map(|p| f64::from(p) / 100.0);
                    }
                    Some(KaraokeProgress::Downloading { .. }) => {
                        view.state = KaraokeState::Downloading;
                        view.message = Some("Downloading the instrumental".to_owned());
                    }
                }
            }
            Phase::Ready(ready) => {
                let stems = &ready.stems;
                view.state = KaraokeState::Ready;
                view.has_vocals = stems.vocals.is_some();
                view.has_lyrics = stems.lyrics.is_some();
                view.can_blend = view.has_vocals
                    && self.blend_failed.is_none()
                    && self.mode == KaraokeMode::Instrumental;
                if !view.has_vocals {
                    view.blend_note =
                        Some("No vocals stem for this track · vocal blend is off".to_owned());
                } else if self.blend_failed.is_some() {
                    view.blend_note = Some(BLEND_UNAVAILABLE.to_owned());
                }
                view.message = Some(if view.has_lyrics {
                    "Karaoke ready".to_owned()
                } else {
                    "Karaoke ready · instrumental only".to_owned()
                });
                if !view.has_lyrics {
                    view.detail = Some("The service found no lyrics for this track".to_owned());
                }
            }
            Phase::Failed(failure) => {
                view.state = if *failure == KaraokeFailure::Cancelled {
                    KaraokeState::Cancelled
                } else {
                    KaraokeState::Failed
                };
                view.can_start = true;
                view.message = Some(failure.message().to_owned());
                view.detail = failure.detail();
            }
        }
        view
    }
}

/// Shown instead of the vocal level when the engine cannot mix (its FFmpeg lacks the filters).
const BLEND_UNAVAILABLE: &str = "Vocal blend is not available in this build of the player";

/// The mode and effective vocal level (0 without a vocals stem) carried out on the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    mode: KaraokeMode,
    level: u8,
}

/// One engine change [`SessionKaraoke::plan`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStep {
    /// Add the instrumental stem as an external audio track of the current file and select it.
    AddInstrumental(PathBuf),
    /// Add the vocals stem as an external audio track without selecting it.
    AddVocals(PathBuf),
    SelectAudio(Option<i64>),
    /// Route the file's audio through this `lavfi-complex` graph (for this file only).
    SetGraph(String),
}

impl EngineStep {
    /// The mpv command that carries the step out.
    #[must_use]
    pub fn command(&self) -> Vec<String> {
        let add = |path: &Path, flag: &str, title: &str| {
            vec![
                "audio-add".to_owned(),
                path.to_string_lossy().into_owned(),
                flag.to_owned(),
                title.to_owned(),
            ]
        };
        let set = |name: &str, value: String| vec!["set".to_owned(), name.to_owned(), value];
        match self {
            Self::AddInstrumental(path) => add(path, "select", INSTRUMENTAL_TRACK_TITLE),
            Self::AddVocals(path) => add(path, "auto", VOCALS_TRACK_TITLE),
            Self::SelectAudio(id) => set(
                "aid",
                id.map_or_else(|| "no".to_owned(), |id| id.to_string()),
            ),
            Self::SetGraph(graph) => set("file-local-options/lavfi-complex", graph.clone()),
        }
    }
}

/// Apply one planned karaoke engine step directly to an [`okp_mpv::Mpv`] instance.
#[cfg(feature = "engine")]
pub fn apply_mpv_step(mpv: &okp_mpv::Mpv, step: &EngineStep) -> Result<(), String> {
    if let EngineStep::SelectAudio(id) = step {
        return mpv.select_audio(*id).map_err(|error| error.to_string());
    }
    let command = step.command();
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    mpv.command_async_with_userdata(&command, 0)
        .map_err(|error| error.to_string())
}

#[allow(clippy::too_many_arguments)]
#[derive(PartialEq, Eq)]
enum JobAccess {
    CacheOnly,
    Private,
    Service,
}

fn run_worker(
    media: &Path,
    title: Option<&str>,
    config: &KaraokeServiceConfig,
    cache_dir: &Path,
    ffmpeg: Option<&Path>,
    access: JobAccess,
    run_job: impl FnOnce(&KaraokeJobRequest<'_>) -> Result<KaraokeStems, KaraokeFailure>,
) -> Result<Ready, KaraokeFailure> {
    let cache = KaraokeCache::new(cache_dir);
    // What a player left that was closed in the middle of a download. A job that runs is younger.
    cache.remove_unfinished();
    let stems = if access == JobAccess::CacheOnly {
        cache_key(media)
            .ok()
            .and_then(|key| cache.read(&key))
            .ok_or(KaraokeFailure::CacheMiss)?
    } else {
        let key = cache_key(media).map_err(|error| KaraokeFailure::Io(error.to_string()))?;
        let request = KaraokeJobRequest {
            media,
            title,
            config,
            cache: &cache,
            cache_key: &key,
            allow_network: access == JobAccess::Service,
            ffmpeg,
        };
        run_job(&request)?
    };
    let lyrics = stems.lyrics_document().map(|document| ResolvedLyrics {
        status: if document.has_timings {
            ResolvedLyricsStatus::Synced
        } else {
            ResolvedLyricsStatus::Plain
        },
        origin: LyricsOrigin::Karaoke,
        document,
        message: None,
        detail: None,
    });
    Ok(Ready { stems, lyrics })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Runner that reports one upload step, then waits for the test to release it.
    struct GateRunner {
        release: Mutex<mpsc::Receiver<Result<(), KaraokeFailure>>>,
        instrumental: PathBuf,
        vocals: Option<PathBuf>,
        lyrics: Option<PathBuf>,
    }

    impl KaraokeRunner for GateRunner {
        fn run(
            &self,
            request: &KaraokeJobRequest<'_>,
            cancel: &AtomicBool,
            progress: &dyn Fn(KaraokeProgress),
        ) -> Result<KaraokeStems, KaraokeFailure> {
            if let Some(stems) = request.cache.read(request.cache_key) {
                return Ok(stems);
            }
            if !request.allow_network {
                return Err(KaraokeFailure::Private);
            }
            progress(KaraokeProgress::Uploading { sent: 1, total: 4 });
            let outcome = lock(&self.release)
                .recv()
                .unwrap_or(Err(KaraokeFailure::Cancelled));
            if cancel.load(Ordering::Acquire) {
                return Err(KaraokeFailure::Cancelled);
            }
            outcome.map(|()| KaraokeStems {
                instrumental: self.instrumental.clone(),
                vocals: self.vocals.clone(),
                lyrics: self.lyrics.clone(),
                job_id: Some(3),
            })
        }

        fn check(&self, config: &KaraokeServiceConfig, _cancel: &AtomicBool) -> KaraokeConnection {
            match (config.base_url.as_deref(), config.token.as_deref()) {
                (Some("http://127.0.0.1:9"), _) => {
                    KaraokeConnection::Unreachable("connection refused".to_owned())
                }
                (Some(_), Some("good-token")) => KaraokeConnection::Connected {
                    auth: KaraokeAuthMode::MachineBearer,
                },
                (Some(_), _) => KaraokeConnection::Unauthorized,
                (None, _) => KaraokeConnection::NotSetUp,
            }
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        source: MediaSource,
        release: mpsc::Sender<Result<(), KaraokeFailure>>,
        karaoke: SessionKaraoke,
    }

    fn fixture(with_lyrics: bool) -> Fixture {
        fixture_with(with_lyrics, false)
    }

    fn fixture_with(with_lyrics: bool, with_vocals: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("song.mp3");
        std::fs::write(&media, b"audio").unwrap();
        let instrumental = dir.path().join("karaoke.mp3");
        std::fs::write(&instrumental, b"stem").unwrap();
        let lyrics = dir.path().join("lyrics.lrc");
        std::fs::write(&lyrics, "[00:01.00]One\n[00:02.00]Two\n").unwrap();
        let vocals = dir.path().join("vocals.mp3");
        std::fs::write(&vocals, b"vocals").unwrap();
        let (release, receiver) = mpsc::channel();
        let runner = GateRunner {
            release: Mutex::new(receiver),
            instrumental,
            vocals: with_vocals.then_some(vocals),
            lyrics: with_lyrics.then_some(lyrics),
        };
        let karaoke = SessionKaraoke::with_runner(
            Arc::new(|| {}),
            Some(dir.path().join("cache")),
            KaraokeServiceConfig::new(Some("http://127.0.0.1:9"), None),
            Arc::new(runner),
        );
        Fixture {
            source: MediaSource {
                kind: SourceKind::Local,
                location: media.to_string_lossy().into_owned(),
                path_bytes: None,
            },
            _dir: dir,
            release,
            karaoke,
        }
    }

    fn wait_for(karaoke: &mut SessionKaraoke, state: KaraokeState) {
        let deadline = std::time::Instant::now() + crate::WAIT_LIMIT;
        while std::time::Instant::now() < deadline {
            karaoke.poll();
            if karaoke.view().state == state {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("never reached {state:?}: {:?}", karaoke.view());
    }

    fn track(id: i64, external: bool, selected: bool, title: Option<&str>) -> Track {
        Track {
            id,
            kind: TrackKind::Audio,
            selected,
            external,
            external_filename: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: title.map(str::to_owned),
            lang: None,
            codec: None,
            audio_channels: None,
        }
    }

    #[test]
    fn only_local_audio_files_offer_karaoke() {
        let mut f = fixture(true);
        assert_eq!(f.karaoke.view().state, KaraokeState::Unavailable);
        let url = MediaSource {
            kind: SourceKind::Url,
            location: "https://example.invalid/a.mp3".to_owned(),
            path_bytes: None,
        };
        f.karaoke.observe(Some(&url), true, None, false);
        assert_eq!(f.karaoke.view().state, KaraokeState::Unavailable);
        f.karaoke.observe(Some(&f.source), false, None, false);
        assert_eq!(
            f.karaoke.view().state,
            KaraokeState::Unavailable,
            "video files stay out"
        );
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        let view = f.karaoke.view();
        assert_eq!(view.state, KaraokeState::Idle);
        assert!(view.can_start && view.configured);
    }

    #[test]
    fn job_runs_to_ready_switches_to_instrumental_and_back() {
        let mut f = fixture(true);
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        assert_eq!(
            f.karaoke.dispatch(&KaraokeAction::Start {}).0,
            DispatchResult::Applied {}
        );
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        let view = f.karaoke.view();
        assert_eq!(view.progress, Some(0.25));
        assert!(view.can_cancel && !view.can_start);
        assert_eq!(
            f.karaoke.dispatch(&KaraokeAction::Start {}).0,
            DispatchResult::NoOp {},
            "a second start while running does nothing"
        );
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        let view = f.karaoke.view();
        assert_eq!(view.mode, KaraokeMode::Instrumental);
        assert!(view.has_lyrics);
        let (source, lyrics) = f.karaoke.take_lyrics().unwrap();
        assert_eq!(source.as_ref(), Some(&f.source));
        assert!(f.karaoke.take_lyrics().is_none(), "handed over once");
        let lyrics = lyrics.unwrap();
        assert_eq!(lyrics.origin, LyricsOrigin::Karaoke);
        assert_eq!(lyrics.status, ResolvedLyricsStatus::Synced);

        // First plan adds the instrumental; then nothing until the mode changes.
        let original = [track(1, false, true, None)];
        assert!(matches!(
            f.karaoke.plan(&original),
            Some(EngineStep::AddInstrumental(path)) if path.ends_with("karaoke.mp3")
        ));
        assert_eq!(f.karaoke.plan(&original), None);
        let both = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
        ];
        assert_eq!(
            f.karaoke
                .dispatch(&KaraokeAction::SetMode {
                    mode: KaraokeMode::Original
                })
                .0,
            DispatchResult::Applied {}
        );
        assert_eq!(
            f.karaoke.plan(&both),
            Some(EngineStep::SelectAudio(Some(1)))
        );
        let back = [
            track(1, false, true, None),
            track(2, true, false, Some(INSTRUMENTAL_TRACK_TITLE)),
        ];
        f.karaoke.dispatch(&KaraokeAction::SetMode {
            mode: KaraokeMode::Instrumental,
        });
        assert_eq!(
            f.karaoke.plan(&back),
            Some(EngineStep::SelectAudio(Some(2)))
        );
        // Start on a ready file only switches back to the instrumental.
        f.karaoke.dispatch(&KaraokeAction::SetMode {
            mode: KaraokeMode::Original,
        });
        assert_eq!(
            f.karaoke.dispatch(&KaraokeAction::Start {}).0,
            DispatchResult::Applied {}
        );
        assert_eq!(f.karaoke.view().mode, KaraokeMode::Instrumental);
    }

    fn level(karaoke: &mut SessionKaraoke, level: u8) -> DispatchResult {
        karaoke.dispatch(&KaraokeAction::SetVocalLevel { level }).0
    }

    fn mode(karaoke: &mut SessionKaraoke, mode: KaraokeMode) {
        karaoke.dispatch(&KaraokeAction::SetMode { mode });
    }

    fn graph_step(step: Option<EngineStep>) -> String {
        match step {
            Some(EngineStep::SetGraph(graph)) => graph,
            other => panic!("expected a graph, got {other:?}"),
        }
    }

    const MIX_50: &str =
        "[aid3]volume=0.50[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]";

    #[test]
    fn guide_reuses_the_ready_stems_without_changing_the_saved_level() {
        let mut f = fixture_with(true, true);
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        level(&mut f.karaoke, 35);
        let all = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
            track(3, true, false, Some(VOCALS_TRACK_TITLE)),
        ];
        assert_eq!(
            graph_step(f.karaoke.plan_with_guide(&all, Some(50))),
            MIX_50
        );
        assert!(graph_step(f.karaoke.plan_with_guide(&all, Some(25))).contains("volume=0.25["));
        assert_eq!(
            graph_step(f.karaoke.plan_with_guide(&all, Some(0))),
            "[aid2]anull[ao]"
        );
        assert_eq!(f.karaoke.view().vocal_level, 35);
        assert!(graph_step(f.karaoke.plan_with_guide(&all, None)).contains("volume=0.35["));
    }

    #[test]
    fn vocal_blend_moves_the_file_into_a_graph_and_keeps_it_there() {
        let mut f = fixture_with(true, true);
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        let view = f.karaoke.view();
        assert!(view.has_vocals && view.can_blend && view.blend_note.is_none());
        assert_eq!((view.vocal_level, view.audio_graph), (0, None));

        // Level 0 is slice 1: a plain instrumental track, no graph.
        let original = [track(1, false, true, None)];
        assert!(matches!(
            f.karaoke.plan(&original),
            Some(EngineStep::AddInstrumental(_))
        ));
        let with_instrumental = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
        ];
        assert_eq!(f.karaoke.plan(&with_instrumental), None);

        // 50 %: the vocals stem is added unselected, then mixed once the engine lists it.
        assert_eq!(level(&mut f.karaoke, 50), DispatchResult::Applied {});
        assert_eq!(level(&mut f.karaoke, 50), DispatchResult::NoOp {});
        assert!(matches!(
            f.karaoke.plan(&with_instrumental),
            Some(EngineStep::AddVocals(path)) if path.ends_with("vocals.mp3")
        ));
        assert_eq!(
            f.karaoke.plan(&with_instrumental),
            None,
            "waits for the vocals track instead of adding it twice"
        );
        let all = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
            track(3, true, false, Some(VOCALS_TRACK_TITLE)),
        ];
        assert_eq!(graph_step(f.karaoke.plan(&all)), MIX_50);
        assert_eq!(f.karaoke.view().audio_graph.as_deref(), Some(MIX_50));
        assert_eq!(f.karaoke.plan(&all), None);

        level(&mut f.karaoke, 100);
        assert!(graph_step(f.karaoke.plan(&all)).contains("volume=1.00["));
        // Back to 0 stays in the graph with the bare instrumental.
        level(&mut f.karaoke, 0);
        assert_eq!(graph_step(f.karaoke.plan(&all)), "[aid2]anull[ao]");
        // Original is the file's own track through the graph; the level is kept, not applied.
        mode(&mut f.karaoke, KaraokeMode::Original);
        assert_eq!(graph_step(f.karaoke.plan(&all)), "[aid1]anull[ao]");
        assert!(!f.karaoke.view().can_blend);
        level(&mut f.karaoke, 50);
        assert_eq!(f.karaoke.plan(&all), None);
        assert_eq!(f.karaoke.view().vocal_level, 50);
        mode(&mut f.karaoke, KaraokeMode::Instrumental);
        assert_eq!(graph_step(f.karaoke.plan(&all)), MIX_50);

        assert!(matches!(
            level(&mut f.karaoke, 101),
            DispatchResult::Rejected {
                reason: RejectReason::InvalidArgument,
                ..
            }
        ));
        // A new file drops the graph (the engine's is file-local) but keeps the level.
        f.karaoke.observe(None, false, None, false);
        let view = f.karaoke.view();
        assert_eq!((view.vocal_level, view.audio_graph), (50, None));
    }

    #[test]
    fn a_saved_level_blends_as_soon_as_karaoke_is_ready() {
        let mut f = fixture_with(false, true);
        level(&mut f.karaoke, 40);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        assert!(matches!(
            f.karaoke.plan(&[track(4, false, true, None)]),
            Some(EngineStep::AddInstrumental(_))
        ));
        let with_instrumental = [
            track(4, false, false, None),
            track(5, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
        ];
        assert!(matches!(
            f.karaoke.plan(&with_instrumental),
            Some(EngineStep::AddVocals(_))
        ));
        let all = [
            track(4, false, false, None),
            track(5, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
            track(6, true, false, Some(VOCALS_TRACK_TITLE)),
        ];
        assert_eq!(
            graph_step(f.karaoke.plan(&all)),
            "[aid6]volume=0.40[vocals];[aid5][vocals]amix=inputs=2:normalize=0:duration=first[ao]"
        );
        mode(&mut f.karaoke, KaraokeMode::Original);
        assert_eq!(
            graph_step(f.karaoke.plan(&all)),
            "[aid4]anull[ao]",
            "the track that played before karaoke"
        );
    }

    #[test]
    fn an_engine_that_cannot_mix_turns_the_blend_off_honestly() {
        let mut f = fixture_with(true, true);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        assert!(
            !f.karaoke.graph_failed("No such filter: 'amix'"),
            "no graph yet, nothing to fail"
        );
        let all = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
            track(3, true, false, Some(VOCALS_TRACK_TITLE)),
        ];
        f.karaoke.plan(&[track(1, false, true, None)]);
        level(&mut f.karaoke, 50);
        assert_eq!(graph_step(f.karaoke.plan(&all)), MIX_50);

        // The engine logged that it could not build the graph: the instrumental never stopped.
        assert!(f.karaoke.graph_failed("ffmpeg: No such filter: 'amix'"));
        assert!(!f.karaoke.graph_failed("again"), "reported once");
        let view = f.karaoke.view();
        assert!(view.has_vocals && !view.can_blend);
        assert_eq!(view.audio_graph, None);
        assert_eq!(view.vocal_level, 50, "the saved level is kept");
        assert_eq!(
            view.blend_note.as_deref(),
            Some("Vocal blend is not available in this build of the player")
        );
        assert_eq!(f.karaoke.plan(&all), None, "the instrumental already plays");
        level(&mut f.karaoke, 80);
        assert_eq!(f.karaoke.plan(&all), None, "no new graph is tried");
        mode(&mut f.karaoke, KaraokeMode::Original);
        assert_eq!(
            f.karaoke.plan(&all),
            Some(EngineStep::SelectAudio(Some(1))),
            "Original / Karaoke fall back to plain track switches"
        );
    }

    #[test]
    fn without_a_vocals_stem_the_level_is_kept_but_never_blends() {
        let mut f = fixture(true);
        level(&mut f.karaoke, 60);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        let view = f.karaoke.view();
        assert!(!view.has_vocals && !view.can_blend);
        assert_eq!(view.vocal_level, 60);
        assert_eq!(
            view.blend_note.as_deref(),
            Some("No vocals stem for this track · vocal blend is off")
        );
        assert!(matches!(
            f.karaoke.plan(&[track(1, false, true, None)]),
            Some(EngineStep::AddInstrumental(_))
        ));
        let with_instrumental = [
            track(1, false, false, None),
            track(2, true, true, Some(INSTRUMENTAL_TRACK_TITLE)),
        ];
        assert_eq!(f.karaoke.plan(&with_instrumental), None);
        level(&mut f.karaoke, 80);
        assert_eq!(f.karaoke.plan(&with_instrumental), None);
        assert_eq!(f.karaoke.view().audio_graph, None);
        // Original / Karaoke still switch plain tracks.
        mode(&mut f.karaoke, KaraokeMode::Original);
        assert_eq!(
            f.karaoke.plan(&with_instrumental),
            Some(EngineStep::SelectAudio(Some(1)))
        );
    }

    #[test]
    fn instrumental_only_job_is_honest() {
        let mut f = fixture(false);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        let view = f.karaoke.view();
        assert!(!view.has_lyrics);
        assert_eq!(
            view.message.as_deref(),
            Some("Karaoke ready · instrumental only")
        );
        assert_eq!(f.karaoke.take_lyrics().unwrap().1, None);
    }

    #[test]
    fn cancel_and_failure_are_reported_and_a_new_start_is_offered() {
        let mut f = fixture(true);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        assert_eq!(
            f.karaoke.dispatch(&KaraokeAction::Cancel {}).0,
            DispatchResult::Applied {}
        );
        let view = f.karaoke.view();
        assert_eq!(view.state, KaraokeState::Cancelled);
        assert!(view.can_start && !view.can_cancel);
        // The released worker's late result is stale and ignored.
        f.release.send(Ok(())).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(!f.karaoke.poll());
        assert_eq!(f.karaoke.view().state, KaraokeState::Cancelled);

        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        f.release
            .send(Err(KaraokeFailure::Unreachable("refused".to_owned())))
            .unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Failed);
        let view = f.karaoke.view();
        assert_eq!(
            view.message.as_deref(),
            Some("Karaoke service is unreachable")
        );
        assert_eq!(view.detail.as_deref(), Some("refused"));
        assert!(view.can_start);
    }

    fn cache_ready_result(f: &Fixture) {
        let media = PathBuf::from(&f.source.location);
        let cache = KaraokeCache::new(&media.parent().unwrap().join("cache"));
        let key = cache_key(&media).unwrap();
        let staging = cache.stage(&key).unwrap();
        std::fs::write(
            staging.join(okp_core::karaoke::INSTRUMENTAL_ARTIFACT),
            b"stem",
        )
        .unwrap();
        cache.commit(&key, &staging, Some(7)).unwrap();
    }

    #[test]
    fn open_in_karaoke_starts_from_the_cache_once_the_file_loads() {
        let mut f = fixture(false);
        cache_ready_result(&f);
        f.karaoke.begin_source();
        f.karaoke.start_when_loaded(f.source.clone());
        assert_eq!(f.karaoke.view().state, KaraokeState::Unavailable);
        // Private Session reads the cache; only an upload is off.
        f.karaoke.observe(Some(&f.source), true, Some("Song"), true);
        wait_for(&mut f.karaoke, KaraokeState::Ready);
        assert_eq!(f.karaoke.view().mode, KaraokeMode::Instrumental);

        // Opening the same file again restarts it from the cache.
        f.karaoke.begin_source();
        f.karaoke.start_when_loaded(f.source.clone());
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        wait_for(&mut f.karaoke, KaraokeState::Ready);
    }

    /// #1685: the player was closed while the service was silent in the middle of a download.
    #[cfg(unix)]
    #[test]
    fn a_job_removes_what_an_interrupted_download_has_left_and_no_younger_one() {
        let mut f = fixture(false);
        let cache = KaraokeCache::new(&f._dir.path().join("cache"));
        let (left, runs) = (cache.stage("left").unwrap(), cache.stage("runs").unwrap());
        std::fs::File::open(&left)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * okp_core::karaoke::JOB_DEADLINE)
            .unwrap();
        f.karaoke
            .observe(Some(&f.source.clone()), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        assert!(!left.exists() && runs.exists());
        f.release.send(Err(KaraokeFailure::TooLarge)).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Failed);
    }

    #[test]
    fn open_in_karaoke_after_eviction_keeps_original_and_never_uploads() {
        let mut f = fixture(false);
        cache_ready_result(&f);
        let media = PathBuf::from(&f.source.location);
        let cache = KaraokeCache::new(&media.parent().unwrap().join("cache"));
        std::fs::remove_dir_all(cache.entry_dir(&cache_key(&media).unwrap())).unwrap();
        f.karaoke.begin_source();
        f.karaoke.start_when_loaded(f.source.clone());
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        wait_for(&mut f.karaoke, KaraokeState::Failed);
        let view = f.karaoke.view();
        assert_eq!(view.mode, KaraokeMode::Original);
        assert_eq!(
            view.message.as_deref(),
            Some("Cached karaoke is no longer available")
        );
        assert!(view.can_start);

        // An explicit retry retains the usual Karaoke button behavior.
        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        f.release.send(Ok(())).unwrap();
        wait_for(&mut f.karaoke, KaraokeState::Ready);
    }

    #[test]
    fn open_in_karaoke_is_dropped_by_the_next_open() {
        let mut f = fixture(false);
        cache_ready_result(&f);
        f.karaoke.begin_source();
        f.karaoke.start_when_loaded(f.source.clone());
        f.karaoke.begin_source();
        f.karaoke
            .observe(Some(&f.source), true, Some("Song"), false);
        assert_eq!(f.karaoke.view().state, KaraokeState::Idle);
        thread::sleep(Duration::from_millis(50));
        f.karaoke.poll();
        assert_eq!(f.karaoke.view().state, KaraokeState::Idle);
    }

    #[test]
    fn going_private_cancels_audio_preparation_and_ignores_the_worker() {
        let mut f = fixture(false);
        f.karaoke.observe(Some(&f.source), true, None, false);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Uploading);
        lock(&f.karaoke.inbox).progress = Some(KaraokeProgress::PreparingAudio);
        assert!(f.karaoke.poll());
        let view = f.karaoke.view();
        assert_eq!(view.state, KaraokeState::Checking);
        assert_eq!(
            view.message.as_deref(),
            Some("Preparing a smaller audio copy")
        );
        assert!(view.can_cancel);
        assert!(f.karaoke.set_private(true));
        assert!(f.karaoke.cancel.load(Ordering::Acquire));
        f.release.send(Ok(())).unwrap();
        assert!(!f.karaoke.poll());
        assert_eq!(f.karaoke.view().state, KaraokeState::Cancelled);
    }

    #[test]
    fn private_session_never_uploads_and_track_change_resets() {
        let mut f = fixture(true);
        f.karaoke.observe(Some(&f.source), true, None, true);
        assert!(f.karaoke.view().private_session);
        f.karaoke.dispatch(&KaraokeAction::Start {});
        wait_for(&mut f.karaoke, KaraokeState::Failed);
        assert_eq!(
            f.karaoke.view().message.as_deref(),
            Some("Karaoke is off in a Private Session")
        );
        f.karaoke.observe(None, false, None, true);
        assert_eq!(f.karaoke.view().state, KaraokeState::Unavailable);
        assert_eq!(f.karaoke.view().mode, KaraokeMode::Original);
    }

    #[test]
    fn configure_validates_the_url() {
        let mut f = fixture(true);
        assert!(matches!(
            f.karaoke
                .dispatch(&KaraokeAction::Configure {
                    service_url: Some("ftp://x".to_owned()),
                    token: None
                })
                .0,
            DispatchResult::Rejected { .. }
        ));
        f.karaoke.dispatch(&KaraokeAction::Configure {
            service_url: None,
            token: None,
        });
        assert!(!f.karaoke.view().configured);
    }

    fn settle_check(karaoke: &mut SessionKaraoke) -> KaraokeServiceView {
        for _ in 0..200 {
            karaoke.poll();
            let view = karaoke.service_view();
            if view.connection != KaraokeConnectionState::Testing {
                return view;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("connection test never finished");
    }

    fn save(karaoke: &mut SessionKaraoke, url: &str, token: KaraokeTokenEdit) -> DispatchResult {
        karaoke
            .dispatch(&KaraokeAction::SaveService {
                service_url: url.to_owned(),
                token,
            })
            .0
    }

    #[test]
    fn service_settings_and_connection_test_report_honest_states() {
        let mut f = fixture(true);
        let k = &mut f.karaoke;

        // Blank -> not set up, and testing never reaches the runner.
        assert_eq!(
            save(k, "  ", KaraokeTokenEdit::Clear {}),
            DispatchResult::Applied {}
        );
        let view = k.service_view();
        assert_eq!(view.connection, KaraokeConnectionState::NotSetUp);
        assert_eq!(view.message, "Karaoke service is not set up");
        assert!(!k.view().configured);
        k.dispatch(&KaraokeAction::TestConnection {});
        assert_eq!(
            k.service_view().connection,
            KaraokeConnectionState::NotSetUp
        );

        // A bad URL is rejected and changes nothing.
        assert!(matches!(
            save(k, "svc.example", KaraokeTokenEdit::Keep {}),
            DispatchResult::Rejected {
                reason: RejectReason::InvalidArgument,
                ..
            }
        ));
        assert_eq!(k.service_view().service_url, None);

        // Unreachable.
        save(k, "http://127.0.0.1:9", KaraokeTokenEdit::Keep {});
        assert_eq!(
            k.service_view().connection,
            KaraokeConnectionState::Untested
        );
        k.dispatch(&KaraokeAction::TestConnection {});
        let view = settle_check(k);
        assert_eq!(view.connection, KaraokeConnectionState::Unreachable);
        assert_eq!(view.detail.as_deref(), Some("connection refused"));

        // 401 without a token says to add one.
        save(k, "http://svc.example/", KaraokeTokenEdit::Keep {});
        k.dispatch(&KaraokeAction::TestConnection {});
        let view = settle_check(k);
        assert_eq!(view.connection, KaraokeConnectionState::Unauthorized);
        assert_eq!(view.service_url.as_deref(), Some("http://svc.example"));
        assert!(!view.has_token);
        assert!(view.detail.unwrap().contains("add a service token"));

        // A token: success with the auth mode, and the token is only ever hinted.
        save(
            k,
            "http://svc.example",
            KaraokeTokenEdit::Set {
                token: "good-token".to_owned(),
            },
        );
        k.dispatch(&KaraokeAction::TestConnection {});
        let view = settle_check(k);
        assert_eq!(view.connection, KaraokeConnectionState::Connected);
        assert_eq!(view.auth, Some(KaraokeAuthMode::MachineBearer));
        assert_eq!(view.message, "Connected · Service token");
        assert!(view.has_token);
        assert_eq!(view.token_hint.as_deref(), Some("••••"));
        assert!(!serde_json::to_string(&view).unwrap().contains("good-token"));
        assert!(k.view().configured);

        // Keep keeps the token; saving the same values is a no-op that keeps the result.
        assert_eq!(
            save(k, "http://svc.example", KaraokeTokenEdit::Keep {}),
            DispatchResult::NoOp {}
        );
        assert_eq!(
            k.service_view().connection,
            KaraokeConnectionState::Connected
        );

        // Clearing the token makes the old result stale.
        save(k, "http://svc.example", KaraokeTokenEdit::Clear {});
        let view = k.service_view();
        assert_eq!(view.connection, KaraokeConnectionState::Untested);
        assert!(!view.has_token && view.token_hint.is_none());
    }
}
