//! Off-thread `yt-dlp` resolution for [`crate::Session`] and for a shell that
//! plays through its own engine (Linux GTK, #993).
//!
//! Portable URL validation, discovery, format selection, JSON parsing, and
//! error classification live in [`okp_core::url_resolver`]. This module owns
//! the background worker, monotonic generation guard (so a late completion can
//! never replace a newer source), and process-group cancellation on replacement,
//! close, or session teardown.
//!
//! A YouTube page behind the bot wall walks the recovery chain of
//! [`okp_core::youtube_access`] (#1117). An opted-in account open asks for
//! the existing sign-in first and stops on refusal. Otherwise the worker runs the steps that need
//! nothing from the shell; when they fail and the shell owns a web view
//! ([`SessionUrlResolver::configure_access`]), the resolver asks it for a PO
//! token, then for its sign-in cookies ([`SessionUrlResolver::take_access_events`]),
//! and resumes the chain at that step when the answer comes
//! ([`SessionUrlResolver::access_action`]). A private session never asks for
//! or uses the cookies. The player's own `yt-dlp` copy
//! and the Deno it runs YouTube's JavaScript with ([`okp_core::managed_tools`])
//! are kept current in the background.
//!
//! A shell with its own engine keeps one [`SessionUrlResolver`] and asks it what
//! Open URL shows ([`SessionUrlResolver::open_url_state`]) and what a submitted
//! text does ([`SessionUrlResolver::plan_open_url`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::managed_tools::{self, GithubRelease, ManagedTool, ReleaseSource, ToolSpec};
use okp_core::resolved_stream_cache::{self, ResolvedStreamCache};
use okp_core::url_resolver::youtube_playlist::{FlatPlaylist, PlaylistPage};
use okp_core::url_resolver::{
    self, DEFAULT_RESOLVE_TIMEOUT_MS, OpenUrlPlan, OpenUrlStateView, ResolveControl,
    ResolvedUrlStream, UrlResolveError, UrlResolverConfig, UrlResolverMode,
};
use okp_core::youtube_access::{
    self, AccessMaterial, AccessStep, ExternalCookies, MAX_PO_TOKEN_LIFETIME, PoToken,
    PoTokenCache, RecoveryOutcome, SessionPoToken, SignInOffer, StreamCheck, WebCookie,
};
use okp_core::youtube_direct::GuestPlayer;
use okp_core::youtube_direct_signed::{
    DirectSignedOutcome, DirectSignedPlayer, PendingSignedMetadata, SignedPlayerCache,
};
mod playback;
pub(crate) use playback::StreamRecovery;
pub use playback::{ResolvedPlayback, VodEnd};

use crate::status::{TimedUrlStep, UrlOpenStep};
use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};

pub type Notify = Arc<dyn Fn() + Send + Sync>;
/// Custom direct guest callback, recording a definitive visionOS response.
pub type ResolveGuest =
    Arc<dyn Fn(&str, &ResolveControl, &AtomicBool) -> Option<ResolvedUrlStream> + Send + Sync>;

/// How long the resolver waits for the shell to answer a request before it
/// goes on without that step.
pub const SHELL_ANSWER_TIMEOUT: Duration = Duration::from_secs(45);
// A cold WebKit network process may need longer than guest token minting.
const ACCOUNT_STORE_TIMEOUT: Duration = Duration::from_secs(10);
const PO_TOKEN_OPEN_BUDGET: Duration = Duration::from_secs(3);
const PREFETCH_MAX_AGE: Duration = Duration::from_secs(30);
/// A queued track is reached minutes after its resolve started, so the queue's
/// prefetch stays adoptable for longer than the Open URL dialog's.
const QUEUE_PREFETCH_MAX_AGE: Duration = Duration::from_secs(15 * 60);
/// How long an open waits for the player's first own `yt-dlp` and Deno
/// before it goes on with whatever is there.
pub const MANAGED_TOOL_WAIT: Duration = Duration::from_secs(180);
const RECOVERY_HINT_AGE: Duration = Duration::from_secs(5 * 60);
const EJS_FAILURE_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq, Hash)]
struct EjsBrokerKey {
    yt_dlp: PathBuf,
    deno: PathBuf,
    solver_hash: String,
    cache_dir: Option<PathBuf>,
    account_scope: bool,
}

struct CachedEjsBroker {
    key: EjsBrokerKey,
    broker: Arc<okp_core::youtube_ejs::EjsBroker>,
}

/// Terminal result of one background `yt-dlp` resolution.
pub struct ResolveCompletion {
    pub generation: u64,
    pub original_url: String,
    pub resume_from: Option<f64>,
    pub request_id: u64,
    pub outcome: Result<ResolvedUrlStream, UrlResolveError>,
    /// Account media cannot share byte ranges with guest playback.
    pub(crate) signed_in: bool,
    signed_metadata: Option<Box<PendingSignedMetadata>>,
    pub(crate) probed_tracks: Option<okp_core::youtube_stream::ProbedVodTracks>,
}

impl ResolveCompletion {
    /// Bind the late reply to the load that accepted this resolved stream.
    pub fn bind_signed_metadata(&mut self, load: SignedMetadataLoad) -> Option<SignedOpenMetadata> {
        self.signed_metadata
            .take()
            .map(|pending| SignedOpenMetadata { load, pending })
    }

    /// Play the AV1 track in the place of the H.264 one. False without one.
    pub fn choose_av1(&mut self) -> bool {
        let chosen = self
            .outcome
            .as_mut()
            .is_ok_and(ResolvedUrlStream::choose_av1);
        if chosen {
            self.probed_tracks = None; // the first bytes are of the other track
        }
        chosen
    }
}

/// Identity of the engine load and the privacy boundary under which it opened.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignedMetadataLoad {
    pub source_generation: u64,
    pub engine_entry: Option<i64>,
    pub private_switches: u64,
    pub private: bool,
}

/// The consumer has to wait for FileLoaded so chapters target the new media.
pub enum SignedMetadataStatus {
    Opening,
    Loaded,
    Discard,
}

pub struct SignedOpenMetadata {
    load: SignedMetadataLoad,
    pending: Box<PendingSignedMetadata>,
}

impl SignedOpenMetadata {
    /// Deliver once, only for this load and before the next privacy boundary.
    pub fn poll(
        slot: &mut Option<Self>,
        load: SignedMetadataLoad,
        status: SignedMetadataStatus,
    ) -> Option<Box<ResolvedUrlStream>> {
        let mut work = slot.take()?;
        if work.load != load || load.private {
            return None;
        }
        match status {
            SignedMetadataStatus::Discard => None,
            SignedMetadataStatus::Opening => {
                *slot = Some(work);
                None
            }
            SignedMetadataStatus::Loaded => match work.pending.try_complete() {
                Ok(mut stream) => {
                    stream.title = stream
                        .title
                        .take()
                        .filter(|title| youtube_access::is_video_title(title));
                    Some(stream)
                }
                Err(mpsc::TryRecvError::Empty) => {
                    *slot = Some(work);
                    None
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            },
        }
    }
}

struct ActiveResolution {
    generation: u64,
    executable: PathBuf,
    control: Arc<ResolveControl>,
}

struct Prefetch {
    url: String,
    format: String,
    executable: PathBuf,
    started: Instant,
    control: Arc<ResolveControl>,
    result: Receiver<PrefetchUpdate>,
    buffered: Vec<PrefetchUpdate>,
    confirmed: Arc<AtomicBool>,
    guest_replied: Arc<AtomicBool>,
    guest: Option<GuestReply>,
    /// The outcome, once [`SessionUrlResolver::poll_queue_prefetch`] has
    /// taken it off `result`.
    finished: Option<Box<RecoveryOutcome>>,
}

impl Prefetch {
    /// True while the resolve is still running (no outcome taken yet).
    fn in_flight(&self) -> bool {
        self.finished.is_none()
    }

    /// True once the resolve is over and gave a stream.
    fn resolved(&self) -> bool {
        self.finished
            .as_ref()
            .is_some_and(|outcome| outcome.result.is_ok())
    }

    /// Hand a finished outcome back through `result`, as the worker sent it,
    /// for the open that adopts this prefetch.
    fn replay_finished(mut self) -> Self {
        if let Some(outcome) = self.finished.take() {
            let (sender, result) = mpsc::channel();
            let _ = sender.send(PrefetchUpdate::Finished(outcome));
            self.result = result;
        }
        self
    }
}

enum PrefetchUpdate {
    Step(AccessStep),
    Finished(Box<RecoveryOutcome>),
}

/// One open request as it moves along the recovery chain.
#[derive(Clone)]
struct Job {
    executable: PathBuf,
    original_url: String,
    resume_from: Option<f64>,
    request_id: u64,
    format: String,
    video_id: Option<String>,
    max_attempts: usize,
    /// Every step run so far, across resumes.
    tried: Vec<AccessStep>,
    asked_po_token: bool,
    asked_cookies: bool,
    /// This open already resolves the page again because its previous stream
    /// was refused or could not be played (#1273); a failure of this one is
    /// final.
    refusal_retry: bool,
    /// When a configured signed-in cookies file starts first and hits a bot wall,
    /// fall back once to unauthenticated public `AlternativeClients`.
    file_signed_fallback: bool,
    /// The first sanitized bot-wall detail seen in this job, kept for logs.
    bot_wall_detail: Option<String>,
}

pub(crate) enum UrlOpenUpdate {
    AccountUnavailable,
    Step(TimedUrlStep),
    DirectUnavailable(TimedUrlStep),
    Title(String),
    Playlist {
        request_id: u64,
        resume_from: Option<f64>,
        outcome: Result<FlatPlaylist, UrlResolveError>,
    },
}

struct WorkerResult {
    generation: u64,
    finished: Instant,
    job: Job,
    outcome: RecoveryOutcome,
    signed_metadata: Option<Box<PendingSignedMetadata>>,
    /// The stream came from [`ResolvedStreamCache`]; no `yt-dlp` ran.
    from_cache: bool,
}

struct GuestCandidate {
    finished: Instant,
    job: Job,
    stream: ResolvedUrlStream,
}

/// What an open may use of the viewer's sign-in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignIn {
    Allowed,
    /// The connected account had nothing to give.
    NoAccount,
    /// A private session was on during this open: no cookies at all, to its end.
    Withheld,
}

struct CarriedRace {
    page_key: String,
    format: String,
    executable: PathBuf,
    generation: u64,
    active: Option<ActiveResolution>,
    inbox: Arc<Mutex<Option<WorkerResult>>>,
    updates: Arc<Mutex<Vec<UrlOpenUpdate>>>,
}

impl Drop for CarriedRace {
    fn drop(&mut self) {
        if let Some(active) = &self.active {
            active.control.cancel();
        }
    }
}

type GuestReply = Receiver<Option<(Instant, ResolvedUrlStream)>>;

struct GuestRace {
    receiver: GuestReply,
    control: Arc<ResolveControl>,
    job: Job,
}

impl GuestRace {
    fn try_recv(&self) -> Result<Option<GuestCandidate>, mpsc::TryRecvError> {
        Ok(self.receiver.try_recv()?.map(|(finished, mut stream)| {
            // The dialog and Open can refer to the same video via different
            // URL shapes. The accepted open owns the identity and resume point.
            stream.original_url.clone_from(&self.job.original_url);
            GuestCandidate {
                finished,
                job: self.job.clone(),
                stream,
            }
        }))
    }
}

/// The stream the current open started with, while that open lasts. A kept
/// or guest stream was handed out without a `yt-dlp` run or a check, so when
/// YouTube refuses it or the engine cannot play it, the page resolves afresh
/// once. A fresh stream can still be refused by the host when the engine
/// opens it (#1273): then the page resolves again once, from the next step.
struct Served {
    generation: u64,
    original_url: String,
    format: String,
    guest: bool,
    /// Resolved by `yt-dlp` for this open (cold or prefetched), not reused.
    fresh: bool,
    /// The step that resolved a fresh stream.
    produced_by: Option<AccessStep>,
    account_epoch: Option<u64>,
    /// This open is already a re-resolve: its failure is final.
    refusal_retry: bool,
}

/// How the next start of a page resolves after its stream was given up.
struct RetryHint {
    page: String,
    /// Skip the resolved-stream cache.
    fresh: bool,
    start: AccessStep,
    account_epoch: Option<u64>,
    refusal_retry: bool,
    /// A host refusal may use one fresh guest. A guest refusal, a signed
    /// retry and an interrupted VOD must stay on their selected path.
    allow_ephemeral: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Awaiting {
    Account,
    PoToken,
    Cookies,
}

struct Pending {
    generation: u64,
    job: Job,
    awaiting: Awaiting,
    deadline: Instant,
}

/// An open waiting for the first install of the managed tools (#1230).
struct AwaitingTools {
    original_url: String,
    resume_from: Option<f64>,
    request_id: u64,
    deadline: Instant,
}

#[derive(Clone, Copy)]
struct CurrentOpenStep {
    step: UrlOpenStep,
    attempts: Option<(usize, usize)>,
}

/// Manages `yt-dlp` configuration and at most one in-flight resolution job.
pub struct SessionUrlResolver {
    config: UrlResolverConfig,
    // No video id, visitor or URL is kept for the public client order.
    recovered_at: Option<Instant>,
    awaiting_recovery_load: bool,
    mpv_options: Vec<(String, String)>,
    generation: u64,
    active: Option<ActiveResolution>,
    /// The Open URL dialog's speculative resolve.
    prefetch: Option<Prefetch>,
    /// The next queued track's speculative resolve (#1242). Separate from the
    /// dialog's so neither evicts the other, and kept across [`Self::cancel`]
    /// because the queue, not the open being replaced, owns it.
    queue_prefetch: Option<Prefetch>,
    resolve_guest: Option<ResolveGuest>,
    resolve_guest_ephemeral: Option<ResolveGuest>,
    guest_result: Option<GuestRace>,
    extractor_failure: Option<ResolveCompletion>,
    guest_started: bool,
    guest_metadata: Option<ResolvedUrlStream>,
    /// The direct stream is eligible for reuse only after its independent check.
    guest_stream: Option<ResolvedUrlStream>,
    guest_cached: bool,
    /// In-flight racing extractor carried across a guest refusal reopen so it is not restarted.
    carried_race: Option<CarriedRace>,
    /// The replacement open owns the request ID and playback position.
    carried_request: Option<(u64, u64, Option<f64>)>,
    /// The extractor's result for the page a guest stream plays, kept so a
    /// guest stream the engine cannot open falls back to it at once.
    guest_fallback: Option<ResolveCompletion>,
    inbox: Arc<Mutex<Option<WorkerResult>>>,
    updates: Arc<Mutex<Vec<UrlOpenUpdate>>>,
    /// Current open stage for shells that drive [`SessionUrlResolver`] directly
    /// (Linux GTK, #1250), reset on each cancel/new open so stale workers cannot
    /// overwrite it.
    current_step: Arc<Mutex<Option<CurrentOpenStep>>>,
    notify: Notify,
    /// A completion decided on the session's thread (a shell answer ended the chain).
    ready: Option<ResolveCompletion>,
    pending: Option<Pending>,
    awaiting_tools: Option<AwaitingTools>,
    access_events: Vec<YoutubeAccessEvent>,
    web_view: bool,
    account_connected: bool,
    // This identifies a connection, never a cookie or user identifier.
    account_epoch: u64,
    // No cookies here. Only enough state to cancel a signed-in worker on sign-out.
    account_job: Option<Job>,
    /// True on desktop shells without an embedded web view that offer opt-in
    /// YouTube access recovery (browser cookies, cookies file, session PO token)
    /// in Settings (#1264).
    settings_recovery: bool,
    private: bool,
    po_tokens: PoTokenCache,
    /// User-supplied session PO token (in memory only, capped at
    /// [`MAX_PO_TOKEN_LIFETIME`], never used in a private session).
    session_po_token: Option<(SessionPoToken, Instant)>,
    /// Explicit opt-in external cookies (browser or Netscape file); never used
    /// in a private session.
    external_cookies: Option<ExternalCookies>,
    /// A private session was on at some time during the current lookup, which goes on without
    /// the viewer's cookies to its end.
    cookies_withheld: bool,
    /// Streams resolved earlier in this run, so reopening a page skips
    /// `yt-dlp` while its addresses stay valid. Not used in a private session.
    streams: ResolvedStreamCache,
    served: Option<Served>,
    /// The check of the kept stream the current open started with, done
    /// alongside playback: the generation it belongs to and what YouTube said.
    check_inbox: Arc<Mutex<Option<(u64, StreamCheck)>>>,
    /// The page the next start opens without the guest race. For a refused
    /// cached stream, skip the resolved-stream cache as well.
    retry_hint: Option<RetryHint>,
    cookie_dir: PathBuf,
    data_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    /// The managed `yt-dlp`, then the managed Deno; empty when off.
    managed: Vec<ManagedTool>,
    release_source: Arc<dyn ReleaseSource + Send + Sync>,
    update_running: Arc<AtomicBool>,
    update_thread: Option<thread::JoinHandle<()>>,
    first_install: bool,
    prewarm_managed_tools: bool,
    warm_running: Arc<AtomicBool>,
    warm_thread: Option<thread::JoinHandle<()>>,
    standby: url_resolver::SharedStandby,
    standby_allowed: Arc<AtomicBool>,
    binary_warm_allowed: Arc<AtomicBool>,
    public_ejs_broker: Option<CachedEjsBroker>,
    account_ejs_broker: Option<CachedEjsBroker>,
    ejs_failed_until: HashMap<EjsBrokerKey, Instant>,
    direct_signed_player: Arc<DirectSignedPlayer>,
    signed_player_cache: Arc<SignedPlayerCache>,
}

struct DirectSignedTask {
    player: Arc<DirectSignedPlayer>,
    cache: Arc<SignedPlayerCache>,
    cache_dir: Option<PathBuf>,
    broker: Arc<okp_core::youtube_ejs::EjsBroker>,
    cookies: Vec<WebCookie>,
}

#[derive(Default)]
struct SpawnExtras {
    kept: Option<ResolvedUrlStream>,
    prefetch: Option<Prefetch>,
    guest: Option<ResolveGuest>,
    direct_signed: Option<DirectSignedTask>,
    suppress_external_cookies: bool,
}

impl SessionUrlResolver {
    pub fn new(notify: Notify, mpv_options: Vec<(String, String)>) -> Self {
        Self {
            config: UrlResolverConfig::default(),
            mpv_options,
            generation: 0,
            active: None,
            recovered_at: None,
            awaiting_recovery_load: false,
            prefetch: None,
            queue_prefetch: None,
            resolve_guest: None,
            resolve_guest_ephemeral: None,
            guest_result: None,
            extractor_failure: None,
            guest_started: false,
            guest_metadata: None,
            guest_stream: None,
            guest_cached: false,
            carried_race: None,
            carried_request: None,
            guest_fallback: None,
            inbox: Arc::new(Mutex::new(None)),
            updates: Arc::default(),
            current_step: Arc::default(),
            notify: Arc::clone(&notify),
            ready: None,
            pending: None,
            awaiting_tools: None,
            access_events: Vec::new(),
            web_view: false,
            account_connected: false,
            account_epoch: 0,
            account_job: None,
            settings_recovery: false,
            private: false,
            po_tokens: PoTokenCache::default(),
            session_po_token: None,
            external_cookies: None,
            cookies_withheld: false,
            streams: ResolvedStreamCache::default(),
            served: None,
            check_inbox: Arc::new(Mutex::new(None)),
            retry_hint: None,
            cookie_dir: std::env::temp_dir(),
            data_dir: None,
            cache_dir: None,
            managed: Vec::new(),
            release_source: Arc::new(GithubRelease),
            update_running: Arc::new(AtomicBool::new(false)),
            update_thread: None,
            first_install: false,
            prewarm_managed_tools: false,
            warm_running: Arc::new(AtomicBool::new(false)),
            warm_thread: None,
            standby: url_resolver::SharedStandby::default(),
            standby_allowed: Arc::new(AtomicBool::new(false)),
            binary_warm_allowed: Arc::new(AtomicBool::new(false)),
            public_ejs_broker: None,
            account_ejs_broker: None,
            ejs_failed_until: HashMap::new(),
            direct_signed_player: Arc::new(
                DirectSignedPlayer::default().with_metadata_notify(notify),
            ),
            signed_player_cache: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_direct_signed_player_for_test(&mut self, player: Arc<DirectSignedPlayer>) {
        self.direct_signed_player = player;
    }

    /// Feed a signed completion and control when its parsed /next reply arrives.
    #[cfg(feature = "loopback-fixtures")]
    pub fn queue_signed_open_fixture(
        &mut self,
        request_id: u64,
        stream: ResolvedUrlStream,
        player_reply: serde_json::Value,
    ) -> impl FnOnce(serde_json::Value) + use<> {
        let (pending, finish) = PendingSignedMetadata::fixture(stream.clone(), player_reply);
        self.ready = Some(ResolveCompletion {
            generation: self.generation,
            original_url: stream.original_url.clone(),
            resume_from: None,
            request_id,
            outcome: Ok(stream),
            signed_in: true,
            signed_metadata: Some(Box::new(pending)),
            probed_tracks: None,
        });
        finish
    }

    /// Update the resolver mode, executable override, and/or bounded timeout.
    pub fn configure(
        &mut self,
        mode: UrlResolverMode,
        executable: Option<String>,
        timeout_ms: Option<u64>,
    ) -> Result<(), String> {
        let timeout_ms = match timeout_ms {
            Some(0) => return Err("url resolver timeout_ms must be greater than zero".to_owned()),
            Some(ms) => ms,
            None => self.config.timeout_ms.max(1),
        };
        let executable = executable
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        if mode == UrlResolverMode::Executable && executable.is_none() {
            return Err("executable mode requires a non-empty executable path".to_owned());
        }
        self.cancel_prefetch();
        self.cancel_queue_prefetch();
        self.clear_recovery_hint();
        self.clear_standby();
        self.clear_ejs_brokers();
        self.config = UrlResolverConfig {
            mode,
            executable: if mode == UrlResolverMode::Executable {
                executable
            } else {
                None
            },
            timeout_ms: timeout_ms.min(DEFAULT_RESOLVE_TIMEOUT_MS * 4),
            managed_executable: self.config.managed_executable.clone(),
        };
        self.binary_warm_allowed
            .store(self.binary_prewarm_eligible(), Ordering::Release);
        Ok(())
    }

    /// Supply the shell's current raw mpv options before starting a resolve.
    pub fn set_mpv_options(&mut self, options: Vec<(String, String)>) {
        self.mpv_options = options;
        self.clear_standby();
    }

    /// The data directory the player's own `yt-dlp` copy lives under.
    pub fn set_data_dir(&mut self, data_dir: Option<PathBuf>) {
        self.data_dir = data_dir;
        self.clear_standby();
        self.clear_ejs_brokers();
    }

    /// Cache root used for persistent `yt-dlp` player caches in non-Private opens.
    pub fn set_cache_dir(&mut self, cache_dir: Option<PathBuf>) {
        self.cache_dir = cache_dir;
        self.clear_standby();
        self.clear_ejs_brokers();
    }

    /// Enable direct guest playback for a session whose engine can apply
    /// extractor metadata after playback has begun.
    pub fn enable_guest_start(&mut self) {
        self.configure_guest_start(true);
    }

    /// Enable guest resolution without prewarming on a passive relaunch.
    pub(crate) fn configure_guest_start(&mut self, prewarm: bool) {
        let guest = Arc::new(GuestPlayer::default());
        if prewarm {
            let warm = Arc::clone(&guest);
            let _ = thread::Builder::new()
                .name("okp-youtube-guest-warm".to_owned())
                .spawn(move || warm.warm());
        }
        let ephemeral = Arc::clone(&guest);
        self.resolve_guest_ephemeral = Some(Arc::new(move |url, control, refused| {
            ephemeral.resolve_ephemeral(url, control, refused)
        }));
        self.resolve_guest = Some(Arc::new(move |url, control, refused| {
            guest.resolve_recording_reply(url, control, refused)
        }));
    }

    /// Override the direct guest resolvers (tests pass a fake).
    pub fn set_guest_resolvers(
        &mut self,
        cached: Option<ResolveGuest>,
        ephemeral: Option<ResolveGuest>,
    ) {
        self.resolve_guest = cached;
        self.resolve_guest_ephemeral = ephemeral;
    }

    /// Override the direct guest resolver (tests pass a deterministic fake).
    pub fn set_guest_resolver(&mut self, resolver: ResolveGuest) {
        self.resolve_guest = Some(resolver);
    }

    /// Where the temporary sign-in cookies file is written (the system's
    /// per-user temporary directory by default).
    pub fn set_cookie_dir(&mut self, dir: PathBuf) {
        self.cookie_dir = dir;
    }

    /// Where the managed `yt-dlp` copy comes from (tests pass a fake).
    pub fn set_release_source(&mut self, source: Arc<dyn ReleaseSource + Send + Sync>) {
        self.release_source = source;
    }

    /// Enable or disable background pre-warming of managed extractor/JS tools
    /// and an idle standby extractor worker before an open starts.
    pub fn set_prewarm_managed_tools(&mut self, prewarm: bool) {
        self.prewarm_managed_tools = prewarm;
        if !prewarm {
            self.binary_warm_allowed.store(false, Ordering::Release);
            self.clear_standby();
            self.clear_ejs_brokers();
        }
    }

    /// Apply the shell's capabilities (`youtube_access.configure`). Turning the
    /// managed copy on prefers it in discovery and checks for a release when
    /// one is due.
    pub fn configure_access(&mut self, web_view: bool, managed_yt_dlp: bool) {
        self.cancel_prefetch();
        self.cancel_queue_prefetch();
        self.clear_recovery_hint();
        self.clear_standby();
        self.clear_ejs_brokers();
        if !web_view {
            self.account_connected = false;
            self.cancel_account();
        }
        self.web_view = web_view;
        self.managed = match (managed_yt_dlp, self.data_dir.as_deref()) {
            (true, Some(data_dir)) => [ToolSpec::yt_dlp(), ToolSpec::deno()]
                .into_iter()
                .flatten()
                .map(|spec| ManagedTool::new(data_dir, spec))
                .collect(),
            _ => Vec::new(),
        };
        self.config.managed_executable = self
            .managed
            .iter()
            .find(|tool| tool.spec().name == "yt-dlp")
            .map(ManagedTool::executable_path);
        let now = unix_now();
        let any_due = self
            .managed
            .iter()
            .any(|tool| tool.check_due(now, managed_tools::CHECK_INTERVAL));
        let ready_to_warm: Vec<(bool, PathBuf)> = self
            .managed
            .iter()
            .filter(|tool| !tool.check_due(now, managed_tools::CHECK_INTERVAL))
            .filter_map(|tool| {
                tool.installed()
                    .map(|exe| (tool.spec().name == "deno", exe))
            })
            .collect();
        let can_warm_binaries = managed_yt_dlp && self.binary_prewarm_eligible();
        let can_standby = managed_yt_dlp && self.standby_eligible();
        self.binary_warm_allowed
            .store(can_warm_binaries, Ordering::Release);
        self.standby_allowed.store(can_standby, Ordering::Release);
        self.check_managed(managed_tools::CHECK_INTERVAL);
        if (self.account_connected || self.file_cookies_scope())
            && !self.installing_managed_tools()
            && self.binary_prewarm_eligible()
            && (self.external_cookies.is_none() || self.file_cookies_scope())
            && !self.has_session_po_token()
            && !any_due
            && let Some(exe) = self
                .managed
                .iter()
                .find(|t| t.spec().name == "yt-dlp")
                .and_then(ManagedTool::installed)
        {
            let _ = self.resolve_ejs_broker(&exe, true);
        }
        if can_standby
            && !self.installing_managed_tools()
            && !ready_to_warm.is_empty()
            && !self.warm_running.swap(true, Ordering::AcqRel)
        {
            if let Some(prev) = self.warm_thread.take() {
                let _ = prev.join();
            }
            let deno_dir = self.public_deno_cache_dir();
            let standby_key = (!any_due).then(|| self.current_standby_key()).flatten();
            let standby = Arc::clone(&self.standby);
            let standby_allowed = Arc::clone(&self.standby_allowed);
            let binary_allowed = Arc::clone(&self.binary_warm_allowed);
            let running = Arc::clone(&self.warm_running);
            let spawned = thread::Builder::new()
                .name("okp-managed-warm".to_owned())
                .spawn(move || {
                    warm_tools_and_standby(
                        &ready_to_warm,
                        deno_dir.as_deref(),
                        standby_key.as_ref(),
                        &standby,
                        &standby_allowed,
                        &binary_allowed,
                    );
                    running.store(false, Ordering::Release);
                });
            match spawned {
                Ok(handle) => self.warm_thread = Some(handle),
                Err(_) => self.warm_running.store(false, Ordering::Release),
            }
        }
    }

    /// Follow the session's privacy: a private session never asks for or uses
    /// the YouTube sign-in.
    ///
    /// A lookup in progress goes on without the viewer's cookies: a run with them is stopped,
    /// no other one starts, and they do not come back when the private session ends before
    /// the lookup does.
    pub fn set_private(&mut self, private: bool) {
        self.private = private;
        if private {
            self.binary_warm_allowed.store(false, Ordering::Release);
            let signed_in = self.withdraw_account();
            self.withhold_viewer_cookies();
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
            self.clear_recovery_hint();
            self.clear_standby();
            self.clear_ejs_brokers();
            self.clear_account_ejs_disk_cache();
            self.drop_signed_in_answers();
            if let Some(job) = signed_in {
                self.go_on_without_account(job);
            }
        } else {
            self.binary_warm_allowed
                .store(self.binary_prewarm_eligible(), Ordering::Release);
            self.maybe_replenish_standby();
        }
    }

    /// Whether lookups leave the viewer's sign-in out; see [`Self::set_private`].
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.private
    }

    /// The open that was using the viewer's sign-in, or waiting for it, opens as it does
    /// without one.
    fn go_on_without_account(&mut self, job: Job) {
        if self.guest_started {
            // The video plays already. Only its details were still being read.
            self.account_job = None;
            if let Some(active) = self.active.take() {
                active.control.cancel();
            }
        } else if job.refusal_retry {
            // A signed-in stream that was refused never opens under another identity.
            self.end_cancelled(&job);
        } else if job.tried.is_empty() {
            self.start_without_cookies(job);
        } else {
            // The sign-in was the last resort: everything else has been tried.
            self.cancel_active();
            self.ready = self.advance(self.generation, job, false);
            (self.notify)();
        }
    }

    /// Look the video up anew, to the end without the viewer's cookies.
    fn start_without_cookies(&mut self, job: Job) {
        self.start_with_account(
            job.executable,
            job.original_url,
            job.resume_from,
            job.request_id,
            SignIn::Withheld,
        );
    }

    /// A stream found with the viewer's sign-in and not played yet. The one kept behind a
    /// guest stream goes. The one that is to open now is looked up again without it.
    fn drop_signed_in_answers(&mut self) {
        let signed_in = |answer: &mut ResolveCompletion| answer.signed_in && answer.outcome.is_ok();
        if self.guest_fallback.take_if(signed_in).is_some() {
            self.guest_metadata = None;
        }
        if let Some(answer) = self.ready.take_if(signed_in) {
            self.start_when_ready(answer.original_url, answer.resume_from, answer.request_id);
        }
    }

    fn withhold_viewer_cookies(&mut self) {
        self.cookies_withheld = true;
        let carried = self
            .carried_race
            .as_ref()
            .and_then(|race| race.active.as_ref());
        for lookup in self.active.iter().chain(carried) {
            lookup.control.withdraw_viewer_cookies();
        }
    }

    fn clear_standby(&self) {
        self.standby_allowed.store(false, Ordering::Release);
        let stale = self
            .standby
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(stale);
    }

    fn clear_recovery_hint(&mut self) {
        self.recovered_at = None;
        self.awaiting_recovery_load = false;
    }

    /// A probe alone cannot confirm that the selected streams are playable.
    pub(crate) fn current_file_loaded(&mut self) {
        if std::mem::take(&mut self.awaiting_recovery_load) && !self.private {
            self.recovered_at = Some(Instant::now());
        }
        self.maybe_replenish_standby();
    }

    pub(crate) fn account_open(&self, url: &str) -> bool {
        self.account_connected
            && self.web_view
            && !self.private
            && self.config.mode == UrlResolverMode::System
            && youtube_access::is_account_video(url)
    }

    /// Even a sign-out between a refusal and the engine reopen must not
    /// substitute a guest replay for an expired authenticated stream.
    pub(crate) fn signed_retry(&self, url: &str) -> bool {
        self.retry_hint.as_ref().is_some_and(|hint| {
            hint.account_epoch.is_some() && hint.page == resolved_stream_cache::page_key(url)
        })
    }

    fn trusted_extractor(&self, executable: &Path) -> bool {
        // The first zip-directory upgrade can leave the prior single-file
        // release active. Match the same owned paths as discovery, never PATH.
        self.config.mode == UrlResolverMode::System
            && (self.managed_executable() == Some(executable) && executable.is_file()
                || self
                    .managed
                    .iter()
                    .find(|tool| tool.spec().name == "yt-dlp")
                    .and_then(ManagedTool::installed)
                    .as_deref()
                    == Some(executable))
    }

    fn cancel_account(&mut self) {
        if let Some(job) = self.withdraw_account() {
            self.end_cancelled(&job);
        }
    }

    fn end_cancelled(&mut self, job: &Job) {
        self.cancel_active();
        self.ready = Some(completion(
            self.generation,
            job,
            Err(UrlResolveError::Cancelled),
        ));
        (self.notify)();
    }

    /// End every use of the connected account. The open that was using it, or waiting for it,
    /// is the caller's to finish.
    fn withdraw_account(&mut self) -> Option<Job> {
        self.account_epoch = self.account_epoch.wrapping_add(1);
        if let Some(pending) = self.take_pending(Awaiting::Cookies, None) {
            self.ready = self.advance(pending.generation, pending.job, false);
            (self.notify)();
        }
        let job = self.account_job.take().or_else(|| {
            self.pending
                .as_ref()
                .filter(|p| p.awaiting == Awaiting::Account)
                .map(|p| p.job.clone())
        });
        self.access_events
            .retain(|event| matches!(event, YoutubeAccessEvent::MintPoToken { .. }));
        job
    }

    /// Advertise that this shell can recover from YouTube bot walls via
    /// Settings (opt-in browser cookies, cookies file, or session PO token)
    /// when it has no embedded web view (#1264).
    pub fn set_settings_recovery(&mut self, available: bool) {
        self.settings_recovery = available;
    }

    /// Configure the explicit opt-in external cookie supply for YouTube
    /// recovery (#1264). Never used while the session is private.
    pub fn set_external_cookies(&mut self, cookies: Option<ExternalCookies>) {
        if self.external_cookies != cookies {
            self.external_cookies = cookies;
            self.clear_standby();
            self.clear_ejs_brokers();
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
            if self.external_cookies.is_none() {
                self.maybe_replenish_standby();
            }
        }
    }

    /// Set or clear an in-memory, session-scoped PO token (#1264). Kept for at
    /// most [`MAX_PO_TOKEN_LIFETIME`], never persisted, and never used in a
    /// private session. Returns `false` if a supplied token is malformed.
    pub fn set_session_po_token(
        &mut self,
        token: Option<SessionPoToken>,
        lifetime: Duration,
    ) -> bool {
        match token {
            None => {
                if self.session_po_token.take().is_some() {
                    self.clear_standby();
                    self.clear_ejs_brokers();
                    self.cancel_prefetch();
                    self.cancel_queue_prefetch();
                    self.maybe_replenish_standby();
                }
                true
            }
            Some(raw) => {
                let Some(validated) = raw.validated() else {
                    return false;
                };
                let lifetime = lifetime.min(MAX_PO_TOKEN_LIFETIME);
                if lifetime.is_zero() {
                    self.session_po_token = None;
                } else {
                    self.session_po_token = Some((validated, Instant::now() + lifetime));
                }
                self.clear_standby();
                self.clear_ejs_brokers();
                self.cancel_prefetch();
                self.cancel_queue_prefetch();
                if self.session_po_token.is_none() {
                    self.maybe_replenish_standby();
                }
                true
            }
        }
    }

    /// True while an unexpired session PO token is held in memory.
    #[must_use]
    pub fn has_session_po_token(&self) -> bool {
        self.session_po_token
            .as_ref()
            .is_some_and(|(_, expires)| *expires > Instant::now())
    }

    fn po_token_for(&mut self, video_id: &str) -> Option<PoToken> {
        let now = Instant::now();
        if let Some(token) = self.po_tokens.get(video_id, now) {
            return Some(token);
        }
        if self.private {
            return None;
        }
        if let Some((token, expires)) = &self.session_po_token {
            if *expires > now {
                return token.for_video(video_id);
            }
            self.session_po_token = None;
        }
        None
    }

    /// The streams kept for reopening (tests).
    #[must_use]
    pub fn cached_streams(&self) -> usize {
        self.streams.len()
    }

    #[must_use]
    pub fn replay_youtube(&self, url: &str) -> Option<&youtube_access::YoutubeVideo> {
        if self.private {
            return None;
        }
        let format = self.replay_format_for(url)?;
        self.streams.youtube_page(url, &format, unix_now())
    }

    /// The same for a Facebook or Instagram video.
    #[must_use]
    pub fn replay_web_page(&self, url: &str) -> Option<&okp_core::web_page::WebPage> {
        if self.private {
            return None;
        }
        let format = self.replay_format_for(url)?;
        self.streams.web_page(url, &format, unix_now())
    }

    /// Wait for a running managed-copy update to finish (tests).
    pub fn wait_for_managed_update(&mut self) {
        if let Some(handle) = self.update_thread.take() {
            let _ = handle.join();
        }
    }

    /// Wait for a running managed-tool prewarm or standby spawn to finish (tests).
    pub fn wait_for_managed_warm(&mut self) {
        if let Some(handle) = self.warm_thread.take() {
            let _ = handle.join();
        }
    }

    fn binary_prewarm_eligible(&self) -> bool {
        self.prewarm_managed_tools && !self.private && self.config.mode == UrlResolverMode::System
    }

    fn standby_eligible(&self) -> bool {
        self.binary_prewarm_eligible()
            && !self.account_connected
            && self.external_cookies.is_none()
            && !self.has_session_po_token()
            && !self
                .mpv_options
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("ytdl-format"))
    }

    fn public_yt_dlp_cache_dir(&self) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .filter(|dir| !self.private && !dir.as_os_str().is_empty())
            .map(|dir| dir.join("yt-dlp"))
    }

    fn public_deno_cache_dir(&self) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .filter(|dir| !self.private && !dir.as_os_str().is_empty())
            .map(|dir| dir.join("deno"))
    }

    fn public_ejs_cache_dir(&self) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .filter(|dir| !self.private && !dir.as_os_str().is_empty())
            .map(|dir| dir.join("yt-ejs"))
    }

    fn account_ejs_cache_dir(&self) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .filter(|dir| !self.private && !dir.as_os_str().is_empty())
            .map(|dir| dir.join("yt-ejs-account"))
    }

    fn clear_account_ejs_disk_cache(&self) {
        if let Some(dir) = self
            .cache_dir
            .as_ref()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join("yt-ejs-account"))
        {
            self.signed_player_cache.clear(Some(&dir));
            okp_core::youtube_ejs::EjsBroker::clear_disk_cache(&dir);
        } else {
            self.signed_player_cache.clear(None);
        }
    }

    fn clear_ejs_brokers(&mut self) {
        self.public_ejs_broker = None;
        self.account_ejs_broker = None;
        self.signed_player_cache.clear(None);
    }

    /// Signed-in cookies file configured outside a private session, with no connected account.
    fn file_cookies_scope(&self) -> bool {
        !self.private
            && !self.account_connected
            && matches!(self.external_cookies, Some(ExternalCookies::File(_)))
    }

    /// The YouTube/Google account cookies of the configured cookies file, when it holds a
    /// live YouTube sign-in. Never read in a private session.
    fn file_account_cookies(&self) -> Option<Vec<WebCookie>> {
        if !self.file_cookies_scope() {
            return None;
        }
        let Some(ExternalCookies::File(path)) = self.external_cookies.as_ref() else {
            return None;
        };
        let raw = std::fs::read_to_string(path).ok()?;
        let account: Vec<WebCookie> = youtube_access::parse_netscape_cookie_text(&raw)
            .into_iter()
            .filter(|cookie| youtube_access::is_account_cookie_domain(&cookie.domain))
            .collect();
        youtube_access::has_youtube_sign_in(&account, unix_now()).then_some(account)
    }

    fn resolve_ejs_broker(
        &mut self,
        executable: &Path,
        account_scope: bool,
    ) -> Option<Arc<okp_core::youtube_ejs::EjsBroker>> {
        let file_scope = account_scope && self.file_cookies_scope();
        if !self.managed_directory_extractor(executable)
            || self.private
            || (self.external_cookies.is_some() && !file_scope)
            || self.has_session_po_token()
            || self.installing_managed_tools()
            || account_scope != (self.account_connected || self.file_cookies_scope())
        {
            return None;
        }
        let deno = self.managed_js_runtime()?;
        let solver_hash = okp_core::youtube_ejs::EjsBroker::bundled_solver_hash(executable)?;
        let cache_dir = if account_scope {
            self.account_ejs_cache_dir()
        } else {
            self.public_ejs_cache_dir()
        };
        let key = EjsBrokerKey {
            yt_dlp: executable.to_path_buf(),
            deno: deno.clone(),
            solver_hash,
            cache_dir: cache_dir.clone(),
            account_scope,
        };
        let slot = if account_scope {
            &mut self.account_ejs_broker
        } else {
            &mut self.public_ejs_broker
        };
        if let Some(cached) = slot.as_ref() {
            if cached.key == key {
                if cached.broker.is_failed() {
                    self.ejs_failed_until
                        .insert(key, Instant::now() + EJS_FAILURE_COOLDOWN);
                    *slot = None;
                    return None;
                }
                return Some(Arc::clone(&cached.broker));
            }
            *slot = None;
        }
        if self
            .ejs_failed_until
            .get(&key)
            .is_some_and(|until| *until > Instant::now())
        {
            return None;
        }
        let broker =
            okp_core::youtube_ejs::EjsBroker::start(executable, &deno, cache_dir.as_deref())?;
        *slot = Some(CachedEjsBroker {
            key,
            broker: Arc::clone(&broker),
        });
        Some(broker)
    }

    fn current_standby_key(&mut self) -> Option<url_resolver::StandbyKey> {
        if !self.standby_eligible() || self.installing_managed_tools() {
            return None;
        }
        let executable = self
            .managed
            .iter()
            .find(|tool| tool.spec().name == "yt-dlp")
            .and_then(ManagedTool::installed)?;
        let broker = self.resolve_ejs_broker(&executable, false);
        standby_key_for_installed(
            &self.managed,
            &executable,
            self.public_yt_dlp_cache_dir().as_deref(),
            self.public_deno_cache_dir().as_deref(),
            self.recovered_at
                .is_some_and(|t| t.elapsed() < RECOVERY_HINT_AGE),
            broker.as_deref(),
        )
    }

    fn maybe_replenish_standby(&mut self) {
        let Some(key) = self.current_standby_key() else {
            return;
        };
        {
            let mut guard = self
                .standby
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_mut()
                .is_some_and(|worker| worker.matches_and_alive(&key))
            {
                return;
            }
            *guard = None;
        }
        self.standby_allowed.store(true, Ordering::Release);
        if self.warm_running.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(prev) = self.warm_thread.take() {
            let _ = prev.join();
        }
        let standby = Arc::clone(&self.standby);
        let allowed = Arc::clone(&self.standby_allowed);
        let running = Arc::clone(&self.warm_running);
        let spawned = thread::Builder::new()
            .name("okp-standby-warm".to_owned())
            .spawn(move || {
                store_standby_if_allowed(&key, &standby, &allowed);
                running.store(false, Ordering::Release);
            });
        match spawned {
            Ok(handle) => self.warm_thread = Some(handle),
            Err(_) => self.warm_running.store(false, Ordering::Release),
        }
    }

    /// The managed Deno executable, once installed.
    #[must_use]
    pub fn managed_js_runtime(&self) -> Option<PathBuf> {
        self.managed
            .iter()
            .find(|tool| tool.spec().name == "deno")
            .and_then(ManagedTool::installed)
    }

    /// The `yt-dlp` options that point it at [`Self::managed_js_runtime`], empty
    /// without one: what background `yt-dlp` jobs pass to match playback.
    #[must_use]
    pub fn js_runtime_args(&self) -> Vec<String> {
        self.managed_js_runtime()
            .map(|deno| youtube_access::js_runtime_args(&deno))
            .unwrap_or_default()
    }

    fn check_managed(&mut self, interval: Duration) {
        let now = unix_now();
        let due: Vec<ManagedTool> = self
            .managed
            .iter()
            .filter(|tool| tool.check_due(now, interval))
            .cloned()
            .collect();
        if due.is_empty() || self.update_running.swap(true, Ordering::AcqRel) {
            return;
        }
        // Installation publishes the files before the first --version exits.
        // Remember whether we started without a usable pair until the update
        // worker releases update_running after both warm-ups have returned.
        self.first_install = self.managed.iter().any(|tool| tool.installed().is_none());
        let running = Arc::clone(&self.update_running);
        let source = Arc::clone(&self.release_source);
        let notify = Arc::clone(&self.notify);
        let prewarm = self.standby_eligible();
        if prewarm {
            self.standby_allowed.store(true, Ordering::Release);
        } else {
            self.clear_standby();
        }
        let deno_dir = prewarm.then(|| self.public_deno_cache_dir()).flatten();
        let yt_dlp_cache_dir = prewarm.then(|| self.public_yt_dlp_cache_dir()).flatten();
        let managed_snapshot = self.managed.clone();
        let recovery_first = self
            .recovered_at
            .is_some_and(|t| t.elapsed() < RECOVERY_HINT_AGE);
        let standby = Arc::clone(&self.standby);
        let allowed = Arc::clone(&self.standby_allowed);
        let spawned = thread::Builder::new()
            .name("okp-yt-dlp-update".to_owned())
            .spawn(move || {
                // A failed check leaves the installed copy (or PATH) in use and
                // is tried again on the next schedule.
                let source_ref = source.as_ref();
                let deno_dir_ref = deno_dir.as_deref();
                thread::scope(|scope| {
                    for tool in &due {
                        scope.spawn(move || {
                            let installed = matches!(
                                tool.update(source_ref, now),
                                Ok(managed_tools::UpdateOutcome::Installed { .. })
                            );
                            if installed && let Some(executable) = tool.installed() {
                                // A warm-up that cannot start only costs the
                                // first open its slow first run.
                                let _ = if tool.spec().name == "deno" {
                                    managed_tools::warm_up_deno(
                                        &executable,
                                        deno_dir_ref,
                                        Duration::from_secs(30),
                                    )
                                } else {
                                    managed_tools::warm_up(&executable, Duration::from_secs(120))
                                };
                            }
                        });
                    }
                });
                if prewarm
                    && let Some(yt_dlp_exe) = managed_snapshot
                        .iter()
                        .find(|tool| tool.spec().name == "yt-dlp")
                        .and_then(ManagedTool::installed)
                    && okp_core::youtube_ejs::EjsBroker::bundled_solver_hash(&yt_dlp_exe).is_none()
                    && let Some(key) = standby_key_for_installed(
                        &managed_snapshot,
                        &yt_dlp_exe,
                        yt_dlp_cache_dir.as_deref(),
                        deno_dir.as_deref(),
                        recovery_first,
                        None,
                    )
                {
                    store_standby_if_allowed(&key, &standby, &allowed);
                }
                running.store(false, Ordering::Release);
                // An open may be waiting for this install.
                notify();
            });
        match spawned {
            Ok(handle) => self.update_thread = Some(handle),
            Err(_) => self.update_running.store(false, Ordering::Release),
        }
    }

    /// Discover `yt-dlp` using the current configuration.
    #[must_use]
    pub fn discover(&self) -> Option<PathBuf> {
        match self
            .managed
            .iter()
            .find(|tool| tool.spec().name == "yt-dlp")
        {
            // The managed copy as it stands now: the unpacked release, or the
            // single-file copy an earlier version left until it is replaced.
            Some(tool) => url_resolver::discover_yt_dlp(&UrlResolverConfig {
                managed_executable: tool.installed(),
                ..self.config.clone()
            }),
            None => url_resolver::discover_yt_dlp(&self.config),
        }
    }

    /// Wait through the first install and its warm-up. An update that
    /// started with usable copies never blocks an open.
    #[must_use]
    pub fn installing_managed_tools(&self) -> bool {
        self.first_install
            && !self.managed.is_empty()
            && self.update_running.load(Ordering::Acquire)
    }

    /// True when a page URL can be resolved now or once the first managed
    /// install finishes ([`Self::start_when_ready`]).
    #[must_use]
    pub fn resolver_expected(&self) -> bool {
        self.installing_managed_tools() || self.discover().is_some()
    }

    /// Current Open URL presentation state (tooling hint and availability).
    #[must_use]
    pub fn open_url_state(&self) -> OpenUrlStateView {
        if self.installing_managed_tools() {
            OpenUrlStateView::preparing()
        } else {
            OpenUrlStateView::new(self.discover().is_some())
        }
    }

    /// Validate and plan an Open URL / paste / drop string without touching playback.
    #[must_use]
    pub fn plan_open_url(&self, text: &str) -> OpenUrlPlan {
        url_resolver::plan_open_url(text, self.resolver_expected())
    }

    /// Format selector chosen for `original_url` given this session's mpv options.
    #[must_use]
    pub fn select_format_for(&self, original_url: &str) -> String {
        url_resolver::select_ytdl_format(
            original_url,
            self.mpv_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
    }

    /// Format selector a replay of `url` is saved with: the one playback resolves a
    /// `yt-dlp` page with, otherwise the user's own `ytdl-format` option, if any.
    #[must_use]
    pub fn replay_format_for(&self, url: &str) -> Option<String> {
        if url_resolver::needs_yt_dlp(url) {
            return Some(self.select_format_for(url));
        }
        okp_core::network_media::url_load_options(
            url,
            self.mpv_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
        .ytdl_format()
        .map(str::to_owned)
    }

    /// True while the current source is still being resolved: a `yt-dlp` run,
    /// or a wait for the shell's PO token or cookies.
    #[must_use]
    pub fn is_resolving(&self) -> bool {
        (self.active.is_some() && !self.guest_started)
            || self.pending.is_some()
            || self.awaiting_tools.is_some()
            || self.ready.is_some()
            || self.extractor_failure.is_some()
    }

    /// Resolve the single YouTube URL currently in the open dialog. The
    /// result belongs to that dialog until an open adopts it. Speculation
    /// never prompts for authentication or touches playback. The queue's
    /// prefetch ([`Self::prefetch_queue`]) is left alone.
    pub fn prefetch(&mut self, url: Option<&str>) {
        let candidate = self.prefetch_candidate(url);
        if self.prefetch.as_ref().is_some_and(|prefetch| {
            candidate.is_some_and(|url| {
                resolved_stream_cache::page_key(url)
                    == resolved_stream_cache::page_key(&prefetch.url)
            }) && prefetch.started.elapsed() < PREFETCH_MAX_AGE
        }) {
            return;
        }
        self.cancel_prefetch();
        if let Some(url) = candidate {
            self.prefetch = self.spawn_prefetch(url, true);
        }
    }

    /// Keep the next queued track's stream resolving while the current one
    /// plays (#1242), so Next and an end-of-file advance adopt it instead of
    /// starting a cold `yt-dlp` run. `None` drops it. The Open URL dialog's
    /// prefetch ([`Self::prefetch`]) is never cancelled or replaced here.
    pub fn prefetch_queue(&mut self, url: Option<&str>) {
        let candidate = self.prefetch_candidate(url);
        if self.queue_prefetch.as_ref().is_some_and(|prefetch| {
            candidate == Some(prefetch.url.as_str())
                && prefetch.started.elapsed() < QUEUE_PREFETCH_MAX_AGE
        }) {
            return;
        }
        self.cancel_queue_prefetch();
        let Some(url) = candidate else { return };
        // A speculative resolve never competes with the open in front of it:
        // two `yt-dlp` and Deno runs at once slow both on a small machine.
        if !self.open_settled() {
            return;
        }
        // The dialog is already resolving this page: an open adopts that one.
        if self.prefetch.as_ref().is_some_and(|prefetch| {
            prefetch.url == url && prefetch.started.elapsed() < PREFETCH_MAX_AGE
        }) {
            return;
        }
        self.queue_prefetch = self.spawn_prefetch(url, false);
    }

    /// True once nothing of the current open is still in flight: no `yt-dlp`
    /// run (also the one that keeps going for metadata after the guest stream
    /// won), no guest race and no wait for the shell or the managed tools.
    /// [`Self::prefetch_queue`] starts only then.
    #[must_use]
    pub fn open_settled(&self) -> bool {
        !self.is_resolving() && self.active.is_none() && self.guest_result.is_none()
    }

    /// The URL the Open URL dialog's prefetch resolves, if one runs.
    #[must_use]
    pub fn dialog_prefetch_url(&self) -> Option<&str> {
        self.prefetch.as_ref().map(|prefetch| prefetch.url.as_str())
    }

    /// The URL the queue's next-track prefetch resolves, if one runs.
    #[must_use]
    pub fn queue_prefetch_url(&self) -> Option<&str> {
        self.queue_prefetch
            .as_ref()
            .map(|prefetch| prefetch.url.as_str())
    }

    fn prefetch_candidate<'a>(&self, url: Option<&'a str>) -> Option<&'a str> {
        url.map(str::trim).filter(|url| {
            !self.private
                && !self.installing_managed_tools()
                && !self.account_open(url)
                && youtube_access::can_prefetch_video(url)
                && !self.resolution_blocks_prefetch(url)
        })
    }

    fn spawn_prefetch(&mut self, url: &str, dialog: bool) -> Option<Prefetch> {
        let format = self.select_format_for(url);
        if self.streams.get(url, &format, unix_now()).is_some() {
            return None;
        }
        let executable = self.discover()?;
        let video_id = youtube_access::youtube_video_id(url);
        let po_token = video_id.as_deref().and_then(|id| self.po_token_for(id));
        let prefetch_guest = dialog
            && !self.private
            && self.allow_guest()
            && self.retry_hint.is_none()
            && po_token.is_none()
            && PlaylistPage::parse(url).is_none()
            && !url
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .contains("/live/");
        let guest_replied = Arc::new(AtomicBool::new(false));
        let confirmed = Arc::new(AtomicBool::new(false));
        let material = self.worker_material_with_priority(
            &executable,
            AccessMaterial {
                guest_visionos_replied: Some(Arc::clone(&guest_replied)),
                dialog_confirmed: Some(Arc::clone(&confirmed)),
                po_token,
                ..AccessMaterial::default()
            },
            dialog,
        );
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let control = Arc::new(ResolveControl::new());
        let worker_control = Arc::clone(&control);
        let (sender, result) = mpsc::channel();
        let (worker_executable, worker_url, worker_format) =
            (executable.clone(), url.to_owned(), format.clone());
        let worker = thread::Builder::new()
            .name("okp-url-prefetch".to_owned())
            .spawn(move || {
                let outcome = youtube_access::resolve_with_recovery(
                    &worker_executable,
                    &worker_url,
                    &worker_format,
                    timeout,
                    &worker_control,
                    AccessStep::Default,
                    &material,
                    |step| {
                        let _ = sender.send(PrefetchUpdate::Step(step));
                    },
                );
                let _ = sender.send(PrefetchUpdate::Finished(Box::new(outcome)));
            });
        worker.ok()?;
        let guest = if prefetch_guest {
            self.guest_request(
                self.resolve_guest.clone(),
                url.to_owned(),
                Arc::clone(&control),
                Arc::clone(&guest_replied),
            )
        } else {
            None
        };
        Some(Prefetch {
            url: url.to_owned(),
            format,
            executable,
            started: Instant::now(),
            control,
            result,
            buffered: Vec::new(),
            confirmed,
            guest_replied,
            guest,
            finished: None,
        })
    }

    /// Take the queue prefetch's outcome off its channel once the worker sent it.
    fn poll_queue_prefetch(&mut self) {
        let Some(prefetch) = self.queue_prefetch.as_mut() else {
            return;
        };
        while prefetch.finished.is_none() {
            match prefetch.result.try_recv() {
                Ok(PrefetchUpdate::Finished(outcome)) => prefetch.finished = Some(outcome),
                Ok(PrefetchUpdate::Step(_)) => {}
                Err(_) => break,
            }
        }
    }

    /// True once the queue's prefetch has resolved its track, so the open of
    /// that track would start from it at once.
    pub fn queue_prefetch_ready(&mut self) -> bool {
        self.poll_queue_prefetch();
        self.queue_prefetch.as_ref().is_some_and(Prefetch::resolved)
    }

    fn cancel_prefetch(&mut self) {
        if let Some(prefetch) = self.prefetch.take() {
            prefetch.control.cancel();
        }
    }

    fn cancel_queue_prefetch(&mut self) {
        if let Some(prefetch) = self.queue_prefetch.take() {
            prefetch.control.cancel();
        }
    }

    /// Prefetch is otherwise independent of the active open, except while that
    /// same watch URL is still being resolved.
    fn resolution_blocks_prefetch(&self, url: &str) -> bool {
        if !self.is_resolving() {
            return false;
        }
        self.resolution_target_url()
            .is_some_and(|active| urls_match_for_prefetch(active, url))
    }

    fn resolution_target_url(&self) -> Option<&str> {
        if let Some(pending) = &self.pending {
            return Some(pending.job.original_url.as_str());
        }
        if let Some(waiting) = &self.awaiting_tools {
            return Some(waiting.original_url.as_str());
        }
        if let Some(ready) = &self.ready {
            return Some(ready.original_url.as_str());
        }
        if let Some(failure) = &self.extractor_failure {
            return Some(failure.original_url.as_str());
        }
        self.served
            .as_ref()
            .map(|served| served.original_url.as_str())
    }

    /// Start resolving `original_url` with the `yt-dlp` discovery finds, or,
    /// while the first managed install runs, once it has finished (or after
    /// [`MANAGED_TOOL_WAIT`]). [`Self::poll`] starts the run then, or reports
    /// [`UrlResolveError::ToolMissing`] when no `yt-dlp` came. Cancels any
    /// previous in-flight resolution first.
    pub fn start_when_ready(
        &mut self,
        original_url: String,
        resume_from: Option<f64>,
        request_id: u64,
    ) {
        if !self.installing_managed_tools()
            && let Some(executable) = self.discover()
        {
            self.start(executable, original_url, resume_from, request_id);
            return;
        }
        self.cancel_active();
        okp_core::open_trace::mark("waiting for the managed yt-dlp");
        set_current_step(&self.current_step, UrlOpenStep::InstallingTools {}, None);
        self.awaiting_tools = Some(AwaitingTools {
            original_url,
            resume_from,
            request_id,
            deadline: Instant::now() + MANAGED_TOOL_WAIT,
        });
    }

    fn poll_awaiting_tools(&mut self) -> Option<ResolveCompletion> {
        let waiting = self.awaiting_tools.as_ref()?;
        if self.installing_managed_tools() && Instant::now() < waiting.deadline {
            return None;
        }
        let waiting = self.awaiting_tools.take()?;
        if let Some(executable) = self.discover() {
            self.start(
                executable,
                waiting.original_url,
                waiting.resume_from,
                waiting.request_id,
            );
            return None;
        }
        // The first managed install failed or its wait ran out: the cold
        // start's missing tool is logged like every other failed lookup.
        clear_current_step(&self.current_step);
        let error = UrlResolveError::ToolMissing;
        log_extractor_failure("Open URL", &error);
        Some(ResolveCompletion {
            generation: self.generation,
            original_url: waiting.original_url,
            resume_from: waiting.resume_from,
            request_id: waiting.request_id,
            outcome: Err(error),
            signed_in: false,
            signed_metadata: None,
            probed_tracks: None,
        })
    }

    /// Expand a page before starting a normal single-video open. The mailbox
    /// belongs to this open only: cancel_active drops it even if the worker
    /// finished just as another source replaced the playlist.
    fn start_playlist(
        &mut self,
        executable: PathBuf,
        page: PlaylistPage,
        resume_from: Option<f64>,
        request_id: u64,
    ) {
        self.cancel();
        self.cancel_queue_prefetch();
        let control = Arc::new(ResolveControl::new());
        self.active = Some(ActiveResolution {
            generation: self.generation,
            executable: executable.clone(),
            control: Arc::clone(&control),
        });
        let updates = Arc::clone(&self.updates);
        let notify = Arc::clone(&self.notify);
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let update = move |outcome| UrlOpenUpdate::Playlist {
            request_id,
            resume_from,
            outcome,
        };
        let step = TimedUrlStep::new(
            request_id,
            UrlOpenStep::Resolve {
                access: AccessStep::Default,
            },
            None,
        );
        set_current_step(
            &self.current_step,
            UrlOpenStep::Resolve {
                access: AccessStep::Default,
            },
            None,
        );
        publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
        let worker = thread::Builder::new()
            .name("okp-youtube-playlist".to_owned())
            .spawn(move || {
                let outcome = page.extract(&executable, timeout, &control);
                if let Err(error) = &outcome {
                    log_extractor_failure("Open playlist", error);
                }
                if !control.is_cancelled() {
                    publish_update(&updates, update(outcome), &notify);
                }
            });
        if let Err(error) = worker {
            let error = UrlResolveError::Failed {
                detail: format!("Could not start playlist lookup: {error}"),
            };
            publish_update(&self.updates, update(Err(error)), &self.notify);
        }
    }

    /// Collect a playlist expansion in a shell that owns its player and does
    /// not present the session's progress steps. The shell commits the queue
    /// and opens the first entry through the usual single-stream path.
    pub fn take_playlist(&mut self) -> Option<Result<FlatPlaylist, UrlResolveError>> {
        self.take_open_updates().into_iter().find_map(|update| {
            if let UrlOpenUpdate::Playlist { outcome, .. } = update {
                self.active = None;
                Some(outcome)
            } else {
                None
            }
        })
    }

    /// Start resolving `original_url` on a dedicated worker thread. Cancels any
    /// previous in-flight resolution first.
    pub fn start(
        &mut self,
        executable: PathBuf,
        original_url: String,
        resume_from: Option<f64>,
        request_id: u64,
    ) {
        self.start_with_account(
            executable,
            original_url,
            resume_from,
            request_id,
            SignIn::Allowed,
        );
    }

    fn start_with_account(
        &mut self,
        executable: PathBuf,
        original_url: String,
        resume_from: Option<f64>,
        request_id: u64,
        sign_in: SignIn,
    ) {
        // Both an immediately available extractor and a just-completed
        // managed install enter here. A watch URL with a list stays single.
        if let Some(page) = PlaylistPage::parse(&original_url) {
            self.start_playlist(executable, page, resume_from, request_id);
            return;
        }
        let saved_carried = self.carried_race.take();
        self.cancel_active();
        self.cookies_withheld = self.private || sign_in == SignIn::Withheld;
        let allow_account = sign_in == SignIn::Allowed;
        self.binary_warm_allowed.store(false, Ordering::Release);
        if self.warm_running.load(Ordering::Acquire) {
            self.standby_allowed.store(false, Ordering::Release);
        }
        okp_core::open_trace::begin(&format!("open request {request_id}"));
        let format = self.select_format_for(&original_url);
        let video_id = youtube_access::youtube_video_id(&original_url);
        let page = resolved_stream_cache::page_key(&original_url);
        let retry = self.retry_hint.take().filter(|hint| hint.page == page);
        let account_retry = retry.as_ref().and_then(|hint| hint.account_epoch);
        let account_available = allow_account
            && self.account_open(&original_url)
            && self.trusted_extractor(&executable);
        if account_available || account_retry.is_some() {
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
            let job = Job {
                executable,
                original_url,
                resume_from,
                request_id,
                format,
                video_id,
                max_attempts: 1,
                tried: Vec::new(),
                // A refused account is terminal. Never re-open it as a guest.
                asked_po_token: true,
                asked_cookies: true,
                refusal_retry: retry.as_ref().is_some_and(|hint| hint.refusal_retry),
                file_signed_fallback: false,
                bot_wall_detail: None,
            };
            if !account_available || account_retry.is_some_and(|epoch| epoch != self.account_epoch)
            {
                self.ready = Some(completion(
                    self.generation,
                    &job,
                    Err(UrlResolveError::Failed {
                        detail: "The YouTube account or its playback tools changed. Open the video again.".to_owned(),
                    }),
                ));
                (self.notify)();
                return;
            }
            self.wait_for_access(self.generation, job, Awaiting::Account, false);
            return;
        }
        self.poll_queue_prefetch();
        let po_token = video_id.as_deref().and_then(|id| self.po_token_for(id));
        let can_ask = video_id.is_some() && self.web_view;
        let has_external_cookies =
            !self.private && !self.account_connected && self.external_cookies.is_some();
        let max_attempts = if okp_core::youtube_open::is_youtube_url(&original_url) {
            2 + usize::from(
                !self.managed_directory_extractor(&executable)
                    && self.managed_js_runtime().is_some(),
            ) + usize::from(can_ask || po_token.is_some())
                + usize::from((can_ask && !self.private) || has_external_cookies)
        } else {
            1
        };
        let kept = if self.private || retry.as_ref().is_some_and(|hint| hint.fresh) {
            None
        } else {
            self.streams.get(&original_url, &format, unix_now())
        };
        // A configured cookies file holding a live YouTube sign-in opens straight on the
        // signed-in fast path (DirectSignedPlayer + warm account EJS broker) like a connected
        // account, with a single public AlternativeClients fallback if the static file is
        // refused. Never read in a private session.
        if allow_account
            && retry.is_none()
            && kept.is_none()
            && video_id.is_some()
            && okp_core::youtube_open::is_youtube_url(&original_url)
            && self.trusted_extractor(&executable)
            && let Some(account) = self.file_account_cookies()
        {
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
            let job = Job {
                executable,
                original_url,
                resume_from,
                request_id,
                format,
                video_id,
                max_attempts: 1,
                tried: Vec::new(),
                asked_po_token: true,
                asked_cookies: true,
                refusal_retry: false,
                file_signed_fallback: true,
                bot_wall_detail: None,
            };
            self.start_signed_in(job, &account);
            return;
        }
        let adoptable = |prefetch: &Prefetch, max_age: Duration| {
            !self.cookies_withheld
                && retry.is_none()
                && kept.is_none()
                && resolved_stream_cache::page_key(&prefetch.url) == page
                && prefetch.format == format
                && prefetch.executable == executable
                && prefetch.started.elapsed() < max_age
        };
        let dialog = self
            .prefetch
            .as_ref()
            .is_some_and(|prefetch| adoptable(prefetch, PREFETCH_MAX_AGE));
        // The queue's prefetch is adopted once it has resolved, and also
        // while it is still resolving the very track being opened (#1345):
        // discarding it on Next would throw away the time already spent and
        // start a second, competing `yt-dlp` run for the same page. A
        // finished-but-failed prefetch is not adopted; the open resolves
        // cold instead (see `spawn_with`, which falls back on a failed
        // adopted outcome).
        let queue_target = !dialog
            && self
                .queue_prefetch
                .as_ref()
                .is_some_and(|prefetch| resolved_stream_cache::page_key(&prefetch.url) == page);
        let queued = queue_target
            && self.queue_prefetch.as_ref().is_some_and(|prefetch| {
                (prefetch.resolved() || prefetch.in_flight())
                    && adoptable(prefetch, QUEUE_PREFETCH_MAX_AGE)
            });
        // The dialog's prefetch belongs to that dialog's open: any other open
        // ends it. The queue's prefetch stays for the queue to retarget unless
        // it was for this very track.
        let prefetch = if dialog {
            self.prefetch.take()
        } else {
            self.cancel_prefetch();
            if queued {
                self.queue_prefetch.take().map(Prefetch::replay_finished)
            } else {
                if queue_target {
                    self.cancel_queue_prefetch();
                }
                None
            }
        };
        if let Some(prefetch) = &prefetch {
            prefetch.confirmed.store(true, Ordering::Release);
        }
        let carried = saved_carried.and_then(|carried| {
            if !self.private
                && kept.is_none()
                && prefetch.is_none()
                && carried.page_key == page
                && carried.format == format
                && carried.executable == executable
            {
                Some(carried)
            } else {
                drop(carried);
                None
            }
        });
        if let Some(mut carried) = carried {
            let carried_gen = carried.generation;
            self.generation = carried_gen;
            self.active = carried.active.take();
            self.cookies_withheld |= self
                .active
                .as_ref()
                .is_some_and(|active| active.control.viewer_cookies_withdrawn());
            self.inbox = Arc::clone(&carried.inbox);
            self.updates = Arc::clone(&carried.updates);
            self.carried_request = Some((carried_gen, request_id, resume_from));
            let step = TimedUrlStep::new(
                request_id,
                UrlOpenStep::Resolve {
                    access: AccessStep::Default,
                },
                Some((1, max_attempts)),
            );
            publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
            (self.notify)();
            return;
        }
        let job = Job {
            executable,
            original_url,
            resume_from,
            request_id,
            format,
            video_id,
            max_attempts,
            tried: Vec::new(),
            asked_po_token: false,
            asked_cookies: self.account_connected,
            refusal_retry: retry.as_ref().is_some_and(|hint| hint.refusal_retry),
            file_signed_fallback: false,
            bot_wall_detail: None,
        };
        let first_step = retry
            .as_ref()
            .map_or(AccessStep::Default, |hint| hint.start);
        let guest_visionos_replied = retry
            .as_ref()
            .is_some_and(|hint| hint.account_epoch.is_none() && !hint.fresh)
            .then(|| Arc::new(AtomicBool::new(true)));
        let guest = if !self.allow_guest()
            || job.video_id.is_none()
            || kept.is_some()
            || retry.as_ref().is_some_and(|hint| !hint.allow_ephemeral)
        {
            None
        } else if self.private || retry.is_some() {
            self.resolve_guest_ephemeral.clone()
        } else {
            self.resolve_guest.clone()
        };
        self.spawn_with(
            job,
            first_step,
            AccessMaterial {
                po_token,
                guest_visionos_replied,
                ..AccessMaterial::default()
            },
            SpawnExtras {
                kept,
                prefetch,
                guest,
                direct_signed: None,
                suppress_external_cookies: false,
            },
        );
    }

    fn allow_guest(&self) -> bool {
        self.config.mode == UrlResolverMode::System
            && self
                .mpv_options
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("ytdl-format"))
    }

    pub(crate) fn checking_guest_start(&self) -> bool {
        self.guest_started && !self.private
    }

    pub(crate) fn waiting_for_guest_replacement(&self) -> bool {
        self.guest_started && self.guest_fallback.is_none() && self.active.is_some()
    }

    fn guest_request(
        &self,
        resolver: Option<ResolveGuest>,
        url: String,
        control: Arc<ResolveControl>,
        visionos_replied: Arc<AtomicBool>,
    ) -> Option<GuestReply> {
        let resolve = resolver?;
        let (sender, receiver) = mpsc::channel();
        let notify = Arc::clone(&self.notify);
        thread::Builder::new()
            .name("okp-youtube-guest".to_owned())
            .spawn(move || {
                let candidate = resolve(&url, &control, &visionos_replied)
                    .filter(|_| !control.is_cancelled())
                    .map(|stream| (Instant::now(), stream));
                if sender.send(candidate).is_ok() {
                    notify();
                }
            })
            .ok()?;
        Some(receiver)
    }

    /// Start a best-effort title lookup. Its mailbox belongs to this open only.
    pub(crate) fn lookup_title(&self, video_id: String) {
        let updates = Arc::clone(&self.updates);
        let notify = Arc::clone(&self.notify);
        let _ = thread::Builder::new()
            .name("okp-url-preview".to_owned())
            .spawn(move || {
                if let Some(title) = youtube_access::preview_title(&video_id) {
                    publish_update(&updates, UrlOpenUpdate::Title(title), &notify);
                }
            });
    }

    pub(crate) fn take_open_updates(&mut self) -> Vec<UrlOpenUpdate> {
        let mut updates = std::mem::take(
            &mut *self
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        // A carried worker still reports progress under the first Open's
        // ID. Cancel must follow the new Open, even when its completion was
        // polled before this drain. cancel_active resets both mailboxes.
        if let Some((_, request_id, _)) = self.carried_request {
            for update in &mut updates {
                if let UrlOpenUpdate::Step(step) | UrlOpenUpdate::DirectUnavailable(step) = update {
                    step.progress.request_id = request_id;
                }
            }
        }
        updates
    }

    fn spawn(&mut self, job: Job, start: AccessStep, material: AccessMaterial) {
        self.spawn_with(job, start, material, SpawnExtras::default());
    }

    /// Limit first-attempt Deno to the current managed directory release.
    /// PATH, legacy single-file installs and explicit overrides retain their
    /// plain attempt even if the player has its own Deno.
    fn managed_directory_extractor(&self, executable: &Path) -> bool {
        self.config.mode == UrlResolverMode::System
            && self.managed_executable() == Some(executable)
            && self.managed.iter().any(|tool| {
                tool.spec().name == "yt-dlp"
                    && matches!(
                        tool.spec().packaging,
                        managed_tools::Packaging::ZipDir { .. }
                    )
            })
    }

    fn worker_material(&mut self, executable: &Path, material: AccessMaterial) -> AccessMaterial {
        self.worker_material_with_priority(executable, material, true)
    }

    fn worker_material_with_priority(
        &mut self,
        executable: &Path,
        material: AccessMaterial,
        is_foreground: bool,
    ) -> AccessMaterial {
        let external_cookies =
            if self.private || self.account_connected || material.cookies.is_some() {
                None
            } else {
                material
                    .external_cookies
                    .or_else(|| self.external_cookies.clone())
            };
        let managed = self.managed_directory_extractor(executable);
        let public = !self.private
            && external_cookies.is_none()
            && material.cookies.is_none()
            && material.po_token.is_none();
        let default_format = !self
            .mpv_options
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("ytdl-format"));
        let direct_vod_open = managed && public && default_format;
        let public_standby_safe =
            direct_vod_open && !self.account_connected && !self.has_session_po_token();
        let account_active = self.account_connected || self.file_cookies_scope();
        let account_ejs_safe = managed
            && !self.private
            && account_active
            && external_cookies.is_none()
            && material.po_token.is_none()
            && !self.has_session_po_token()
            && default_format
            && material
                .cookies
                .as_ref()
                .is_some_and(|cookies| !cookies.is_empty());
        let broker = if public_standby_safe {
            self.resolve_ejs_broker(executable, false)
        } else if account_ejs_safe {
            self.resolve_ejs_broker(executable, true)
        } else {
            None
        };
        let (js_runtime, extra_env) = if let Some(broker) = broker {
            let allow_disk_write = (public_standby_safe && self.public_ejs_cache_dir().is_some())
                || (account_ejs_safe && self.account_ejs_cache_dir().is_some());
            (
                youtube_access::js_runtime_args(broker.shim_path()),
                broker.env_vars(allow_disk_write, is_foreground),
            )
        } else {
            (
                self.managed_js_runtime()
                    .map(|deno| youtube_access::js_runtime_args(&deno))
                    .unwrap_or_default(),
                Vec::new(),
            )
        };
        let capture_public_probe = direct_vod_open && material.stream_check.is_none();
        let capture_isolated_probe = managed
            && !self.private
            && account_active
            && material
                .cookies
                .as_ref()
                .is_some_and(|cookies| !cookies.is_empty())
            && default_format
            && material.stream_check.is_none();
        AccessMaterial {
            cookie_dir: self.cookie_dir.clone(),
            external_cookies,
            js_on_default: managed,
            recovery_first: direct_vod_open
                && self
                    .recovered_at
                    .is_some_and(|t| t.elapsed() < RECOVERY_HINT_AGE),
            prefer_direct_vod: direct_vod_open,
            no_cache: managed && !public,
            cache_dir: self
                .cache_dir
                .as_ref()
                .filter(|dir| managed && public && !dir.as_os_str().is_empty())
                .map(|dir| dir.join("yt-dlp")),
            js_cache_dir: public_standby_safe
                .then(|| self.public_deno_cache_dir())
                .flatten(),
            standby: (public_standby_safe && is_foreground).then(|| Arc::clone(&self.standby)),
            stream_check: material.stream_check.or_else(|| {
                (!(capture_public_probe || capture_isolated_probe)).then_some(if public {
                    youtube_access::probe_public_vod_for_open
                } else {
                    youtube_access::probe_stream_for_open
                })
            }),
            capture_public_vod_probe: capture_public_probe,
            capture_isolated_vod_probe: capture_isolated_probe,
            js_runtime,
            extra_env,
            ..material
        }
    }

    /// Run the chain from `start` on a worker thread, or hand a `kept` stream
    /// back at once: it is checked alongside playback, not before
    /// ([`Self::take_refused`] reports the check).
    fn spawn_with(
        &mut self,
        job: Job,
        start: AccessStep,
        material: AccessMaterial,
        extras: SpawnExtras,
    ) {
        let SpawnExtras {
            kept,
            prefetch,
            guest,
            direct_signed,
            suppress_external_cookies,
        } = extras;
        if let Some(stream) = kept {
            self.generation = self.generation.wrapping_add(1);
            let generation = self.generation;
            okp_core::open_trace::mark("extractor finished ok=true cache=true");
            self.started_kept(generation, &job, &stream);
            self.ready = Some(completion(generation, &job, Ok(stream)));
            (self.notify)();
            return;
        }

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let mut prefetch = prefetch;
        let early_guest = prefetch.as_mut().and_then(|p| p.guest.take());
        let (control, prefetched, guest_replied) = prefetch.map_or_else(
            || (Arc::new(ResolveControl::new()), None, None),
            |prefetch| {
                let updates = prefetch.buffered.into_iter().chain(prefetch.result);
                (
                    prefetch.control,
                    Some(updates),
                    Some(prefetch.guest_replied),
                )
            },
        );
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let worker_control = Arc::clone(&control);
        let inbox = Arc::clone(&self.inbox);
        let updates = Arc::clone(&self.updates);
        let current_step = Arc::clone(&self.current_step);
        let notify = Arc::clone(&self.notify);
        let mut material = self.worker_material(&job.executable, material);
        if suppress_external_cookies || self.cookies_withheld {
            material.external_cookies = None;
        }
        let worker_job = job.clone();

        if guest.is_some() {
            let visionos_replied = guest_replied.unwrap_or_default();
            if let Some(receiver) = early_guest.or_else(|| {
                self.guest_request(
                    guest,
                    job.original_url.clone(),
                    Arc::clone(&control),
                    Arc::clone(&visionos_replied),
                )
            }) {
                self.guest_result = Some(GuestRace {
                    receiver,
                    control: Arc::clone(&control),
                    job: job.clone(),
                });
                material.guest_visionos_replied = Some(visionos_replied);
                set_current_step(&self.current_step, UrlOpenStep::GettingDirect {}, None);
                let step = TimedUrlStep::new(job.request_id, UrlOpenStep::GettingDirect {}, None);
                publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
            }
        }
        let guest_started = self.guest_result.is_some();
        self.active = Some(ActiveResolution {
            generation,
            executable: job.executable.clone(),
            control,
        });

        let spawned = thread::Builder::new()
            .name(format!("okp-url-resolve-{generation}"))
            .spawn(move || {
                let mut attempt = worker_job.tried.len();
                let report = |access, attempt| {
                    let step = TimedUrlStep::new(
                        worker_job.request_id,
                        UrlOpenStep::Resolve { access },
                        Some((attempt, worker_job.max_attempts)),
                    );
                    set_current_step(
                        &current_step,
                        UrlOpenStep::Resolve { access },
                        Some((attempt, worker_job.max_attempts)),
                    );
                    publish_update(&updates, UrlOpenUpdate::Step(step), &notify);
                };
                let mut signed_metadata = None;
                let outcome = 'resolve: {
                    if let Some(updates) = prefetched {
                        for update in updates {
                            match update {
                                PrefetchUpdate::Step(access) => {
                                    attempt += 1;
                                    report(access, attempt);
                                }
                                PrefetchUpdate::Finished(mut outcome) => {
                                    if let Ok(stream) = &mut outcome.result {
                                        stream.original_url.clone_from(&worker_job.original_url);
                                    }
                                    if matches!(
                                        outcome.result,
                                        Ok(_) | Err(UrlResolveError::BotWall { .. })
                                    ) {
                                        break 'resolve *outcome;
                                    }
                                    break;
                                }
                            }
                        }
                        attempt = worker_job.tried.len();
                    }
                    let mut reported_signed_in = false;
                    if let Some(direct) = direct_signed {
                        attempt += 1;
                        report(AccessStep::SignedIn, attempt);
                        reported_signed_in = true;
                        match direct.player.resolve_vod(
                            &worker_job.original_url,
                            &direct.cookies,
                            &direct.broker,
                            &direct.cache,
                            direct.cache_dir.as_deref(),
                            &worker_control,
                        ) {
                            DirectSignedOutcome::Resolved {
                                stream,
                                probed_tracks,
                                rotated_cookies,
                                pending_metadata,
                            } => {
                                signed_metadata = pending_metadata;
                                okp_core::open_trace::mark("direct signed ready");
                                break 'resolve RecoveryOutcome {
                                    result: Ok(*stream),
                                    tried: vec![AccessStep::SignedIn],
                                    rotated_cookies,
                                    recovered_hd: false,
                                    probed_tracks: probed_tracks.map(|b| *b),
                                };
                            }
                            DirectSignedOutcome::LoginRequired(detail) => {
                                okp_core::open_trace::mark("direct signed refused");
                                break 'resolve RecoveryOutcome {
                                    result: Err(UrlResolveError::BotWall {
                                        detail,
                                        tried: vec![AccessStep::SignedIn],
                                        sign_in: SignInOffer::Unavailable,
                                    }),
                                    tried: vec![AccessStep::SignedIn],
                                    rotated_cookies: Vec::new(),
                                    recovered_hd: false,
                                    probed_tracks: None,
                                };
                            }
                            DirectSignedOutcome::Cancelled => {
                                break 'resolve RecoveryOutcome {
                                    result: Err(UrlResolveError::Cancelled),
                                    tried: Vec::new(),
                                    rotated_cookies: Vec::new(),
                                    recovered_hd: false,
                                    probed_tracks: None,
                                };
                            }
                            DirectSignedOutcome::FallbackToYtDlp(reason) => {
                                okp_core::open_trace::mark(&format!(
                                    "direct signed fallback reason={reason}"
                                ));
                            }
                        }
                    }
                    youtube_access::resolve_with_recovery(
                        &worker_job.executable,
                        &worker_job.original_url,
                        &worker_job.format,
                        timeout,
                        &worker_control,
                        start,
                        &material,
                        |access| {
                            if reported_signed_in && access == AccessStep::SignedIn {
                                reported_signed_in = false;
                                return;
                            }
                            attempt += 1;
                            if !guest_started || access != AccessStep::Default {
                                report(access, attempt);
                            }
                        },
                    )
                };
                finish_worker(
                    &inbox,
                    &worker_control,
                    &notify,
                    WorkerResult {
                        generation,
                        finished: Instant::now(),
                        job: worker_job,
                        outcome,
                        signed_metadata,
                        from_cache: false,
                    },
                );
            });

        if let Err(error) = spawned {
            self.cancel_active();
            self.ready = Some(completion(
                generation,
                &job,
                Err(UrlResolveError::Failed {
                    detail: format!("Could not start yt-dlp worker: {error}"),
                }),
            ));
            (self.notify)();
        }
    }

    /// Cancel any in-flight resolution and the Open URL dialog's prefetch, and
    /// invalidate late completions. The queue's next-track prefetch survives:
    /// the open that replaces this one may be the very track it resolves.
    pub fn cancel(&mut self) {
        self.cancel_prefetch();
        self.cancel_active();
    }

    /// [`Self::cancel`] before an open of `url` that goes on to
    /// [`Self::start`]: the Open URL dialog's prefetch of that same page keeps
    /// running, so the start adopts it instead of running `yt-dlp` again
    /// (#1340). The start ends it when it cannot adopt it.
    pub fn cancel_for_open(&mut self, url: &str) {
        if !self
            .prefetch
            .as_ref()
            .is_some_and(|prefetch| urls_match_for_prefetch(&prefetch.url, url))
        {
            self.cancel_prefetch();
        }
        self.cancel_active();
    }

    fn cancel_active(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(active) = self.active.take() {
            active.control.cancel();
        }
        self.pending = None;
        self.account_job = None;
        self.awaiting_tools = None;
        self.ready = None;
        self.served = None;
        if let Some(guest) = self.guest_result.take() {
            guest.control.cancel();
        }
        self.extractor_failure = None;
        self.guest_started = false;
        self.awaiting_recovery_load = false;
        self.guest_metadata = None;
        self.guest_stream = None;
        self.guest_cached = false;
        self.carried_race = None;
        self.carried_request = None;
        self.guest_fallback = None;
        self.access_events.clear();
        self.updates = Arc::default();
        self.current_step = Arc::default();
        // An older probe may finish after the next one. Its response must
        // never overwrite a refusal for the current load.
        self.check_inbox = Arc::default();
        self.inbox = Arc::default();
    }

    /// The requests and write-backs for the shell since the last call.
    pub fn take_access_events(&mut self) -> Vec<YoutubeAccessEvent> {
        std::mem::take(&mut self.access_events)
    }

    /// Collect any completed background prefetch into the in-memory stream cache.
    pub(crate) fn poll_prefetch(&mut self) {
        let Some(prefetch) = self.prefetch.as_mut() else {
            return;
        };
        if matches!(prefetch.buffered.last(), Some(PrefetchUpdate::Finished(_))) {
            if prefetch.started.elapsed() >= PREFETCH_MAX_AGE {
                self.cancel_prefetch();
            }
            return;
        }
        let finished = loop {
            match prefetch.result.try_recv() {
                Ok(step @ PrefetchUpdate::Step(_)) => prefetch.buffered.push(step),
                Ok(PrefetchUpdate::Finished(outcome))
                    if !self.private
                        && outcome.result.is_err()
                        && (prefetch.guest.is_some()
                            || (self.web_view
                                && matches!(
                                    outcome.result,
                                    Err(UrlResolveError::BotWall { .. })
                                ))) =>
                {
                    // Open adopts the pending guest response even if extraction
                    // failed first. Only a confirmed Open may retry or prompt.
                    prefetch.buffered.push(PrefetchUpdate::Finished(outcome));
                    return;
                }
                Ok(PrefetchUpdate::Finished(outcome)) => break *outcome,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.cancel_prefetch();
                    return;
                }
            }
        };
        let prefetch = self.prefetch.take().unwrap();
        prefetch.control.cancel();
        if !self.private
            && let Ok(stream) = finished.result
        {
            self.streams
                .insert(&prefetch.url, &prefetch.format, stream, unix_now());
        }
    }

    /// Collect the completed resolution if it still belongs to the active generation.
    pub fn poll(&mut self) -> Option<ResolveCompletion> {
        self.poll_for_queue(false)
    }

    /// A guest queue stays guest even if Private was switched off while a
    /// lookup was in flight. Its results must not populate the public cache.
    pub(crate) fn poll_for_queue(&mut self, guest_queue: bool) -> Option<ResolveCompletion> {
        if self.awaiting_tools.is_some() {
            return self.poll_awaiting_tools();
        }
        if guest_queue {
            self.cancel_queue_prefetch();
            self.cancel_prefetch();
        } else {
            self.poll_prefetch();
        }
        if let Some(ready) = self.ready.take() {
            return self.finish_extractor(ready);
        }
        if let Some(pending) = &self.pending
            && Instant::now() >= pending.deadline
        {
            let pending = self.pending.take()?;
            if pending.awaiting == Awaiting::Account {
                return Some(completion(
                    pending.generation,
                    &pending.job,
                    Err(UrlResolveError::TimedOut),
                ));
            }
            // Optional recovery steps can be skipped when the shell did not answer.
            return match self.advance(
                pending.generation,
                pending.job,
                pending.awaiting == Awaiting::PoToken,
            ) {
                Some(completion) => self.finish_extractor(completion),
                None => self.poll_guest(),
            };
        }
        let result = {
            let mut slot = self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.take()
        };
        let Some(result) = result else {
            return self.poll_guest();
        };
        if result.generation != self.generation {
            return None;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.generation == result.generation)
        {
            self.active = None;
        }
        let WorkerResult {
            generation,
            finished,
            mut job,
            mut outcome,
            signed_metadata,
            from_cache,
        } = result;
        if let Some((carried_gen, carried_req_id, resume_from)) = self.carried_request
            && carried_gen == generation
        {
            job.request_id = carried_req_id;
            job.resume_from = resume_from;
        }
        if self.cookies_withheld
            && !from_cache
            && outcome.result.is_ok()
            && outcome.tried.contains(&AccessStep::SignedIn)
        {
            // It was found with the viewer's cookies just before a private session began.
            okp_core::open_trace::mark("signed-in result dropped: private session");
            if !self.guest_started {
                self.start_without_cookies(job);
            }
            return None;
        }
        okp_core::open_trace::mark(&format!(
            "extractor finished ok={} cache={from_cache}",
            outcome.result.is_ok()
        ));
        if let Err(error) = &outcome.result {
            log_extractor_failure("Open URL", error);
        }
        // Both workers may have finished before the session woke up. Give
        // the first successful probe the open and keep the full metadata.
        let earlier_guest = if let Some(guest) = &self.guest_result
            && let Ok(Some(candidate)) = guest.try_recv()
            && (outcome.result.is_err() || candidate.finished < finished)
        {
            Some(self.begin_guest_playback(candidate))
        } else {
            None
        };
        self.account_job = None;
        let signed_in = outcome.tried.contains(&AccessStep::SignedIn);
        if let Ok(stream) = &outcome.result {
            if !from_cache && !self.private && !guest_queue && !signed_in {
                // A second set of signed URLs would miss both warm track caches.
                // Keep the verified track pair and merge just the page details.
                let kept = match &self.guest_stream {
                    Some(guest) if self.guest_cached => guest_with_metadata(guest.clone(), stream),
                    _ => stream.clone(),
                };
                self.streams
                    .insert(&job.original_url, &job.format, kept, unix_now());
            }
            if from_cache {
                self.started_kept(generation, &job, stream);
            }
        }
        job.tried.extend(outcome.tried.iter().copied());
        if !outcome.rotated_cookies.is_empty() && !self.private {
            self.access_events.push(YoutubeAccessEvent::CookiesRotated {
                cookies: outcome.rotated_cookies,
            });
        }
        if self.guest_started {
            // The guest stream is already playing. Keep the extractor's full
            // result for metadata, or stay on the direct stream on error.
            self.guest_fallback = outcome.result.as_ref().ok().map(|stream| {
                let mut fallback = completion(generation, &job, Ok(stream.clone()));
                fallback.signed_metadata = signed_metadata;
                fallback
            });
            self.guest_metadata = outcome.result.ok();
            return earlier_guest;
        }
        if !from_cache && outcome.result.is_ok() {
            self.served = Some(Served {
                generation,
                original_url: job.original_url.clone(),
                format: job.format.clone(),
                guest: false,
                fresh: true,
                produced_by: job.tried.last().copied(),
                account_epoch: (signed_in && self.account_connected).then_some(self.account_epoch),
                refusal_retry: job.refusal_retry,
            });
        }
        if !from_cache && !self.private && !guest_queue && !signed_in && job.video_id.is_some() {
            // Consume the hint once. Only another successfully loaded HD
            // recovery can renew it. A failed or superseded load cannot.
            self.recovered_at = None;
            self.awaiting_recovery_load = outcome.recovered_hd && outcome.result.is_ok();
        }
        match outcome.result {
            Err(UrlResolveError::BotWall { detail, .. }) => {
                if job.bot_wall_detail.is_none() && !detail.is_empty() {
                    job.bot_wall_detail = Some(detail);
                }
                if outcome.tried.contains(&AccessStep::PoToken)
                    && let Some(video_id) = &job.video_id
                {
                    // YouTube refused the token; the next attempt mints afresh.
                    self.po_tokens.remove(video_id);
                }
                // A bot wall may mean the extractor is behind: look for a release.
                self.check_managed(managed_tools::BOT_WALL_RECHECK);
                match self.advance(generation, job, false) {
                    Some(completion) => self.finish_extractor(completion),
                    None => self.poll_guest(),
                }
            }
            other => {
                let probed_tracks = (!from_cache && !self.private && !guest_queue && other.is_ok())
                    .then(|| outcome.probed_tracks.take())
                    .flatten()
                    .filter(|tracks| !signed_in || tracks.is_isolated());
                let mut result = completion_with_probe(generation, &job, other, probed_tracks);
                result.signed_metadata = signed_metadata;
                let finished_completion = self.finish_extractor(result);
                if !signed_in
                    && finished_completion
                        .as_ref()
                        .is_some_and(|completion| completion.outcome.is_err())
                {
                    self.maybe_replenish_standby();
                }
                finished_completion
            }
        }
    }

    fn finish_extractor(&mut self, completion: ResolveCompletion) -> Option<ResolveCompletion> {
        if completion.outcome.is_err() && self.guest_result.is_some() {
            // An extractor error is terminal only after the direct lane has
            // also failed its bounded attempt.
            self.extractor_failure = Some(completion);
            return self.poll_guest();
        }
        if let Some(guest) = self.guest_result.take() {
            guest.control.cancel();
        }
        if completion.outcome.is_ok() {
            set_current_step(&self.current_step, UrlOpenStep::OpeningStream {}, None);
        } else {
            clear_current_step(&self.current_step);
        }
        Some(completion)
    }

    fn poll_guest(&mut self) -> Option<ResolveCompletion> {
        match self.guest_result.as_ref()?.try_recv() {
            Ok(Some(candidate)) => Some(self.begin_guest_playback(candidate)),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                let guest = self.guest_result.take()?;
                if let Some(failure) = self.extractor_failure.take() {
                    clear_current_step(&self.current_step);
                    return Some(failure);
                }
                let step = TimedUrlStep::new(
                    guest.job.request_id,
                    UrlOpenStep::Resolve {
                        access: AccessStep::Default,
                    },
                    Some((1, guest.job.max_attempts)),
                );
                if self.open_progress_step() == Some(UrlOpenStep::GettingDirect {}) {
                    set_current_step(
                        &self.current_step,
                        UrlOpenStep::Resolve {
                            access: AccessStep::Default,
                        },
                        Some((1, guest.job.max_attempts)),
                    );
                }
                publish_update(
                    &self.updates,
                    UrlOpenUpdate::DirectUnavailable(step),
                    &self.notify,
                );
                None
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    fn begin_guest_playback(&mut self, candidate: GuestCandidate) -> ResolveCompletion {
        okp_core::open_trace::mark("guest stream wins");
        set_current_step(&self.current_step, UrlOpenStep::OpeningStream {}, None);
        self.guest_result = None;
        self.extractor_failure = None;
        self.guest_started = true;
        self.pending = None;
        self.served = Some(Served {
            generation: self.generation,
            original_url: candidate.job.original_url.clone(),
            format: candidate.job.format.clone(),
            guest: true,
            fresh: false,
            produced_by: None,
            account_epoch: None,
            refusal_retry: candidate.job.refusal_retry,
        });
        self.guest_stream = Some(candidate.stream.clone());
        self.check_alongside(self.generation, &candidate.stream, |stream| {
            let check = youtube_access::check_guest_stream(stream);
            okp_core::open_trace::mark(&format!("guest stream check {check:?}"));
            check
        });
        completion(self.generation, &candidate.job, Ok(candidate.stream))
    }

    /// The extractor behind the staged guest stream failed as well.
    #[cfg(all(test, unix))]
    pub(crate) fn fail_guest_fallback(&mut self) {
        let detail = "The extractor failed too.".to_owned();
        let fallback = self.guest_fallback.as_mut().unwrap();
        fallback.outcome = Err(UrlResolveError::Failed { detail });
    }

    #[cfg(all(test, unix))]
    pub(crate) fn stage_guest_fallback(
        &mut self,
        stream: ResolvedUrlStream,
        request_id: u64,
        resume_from: Option<f64>,
    ) {
        self.guest_started = true;
        self.served = Some(Served {
            generation: self.generation,
            original_url: stream.original_url.clone(),
            format: self.select_format_for(&stream.original_url),
            guest: true,
            fresh: false,
            produced_by: None,
            account_epoch: None,
            refusal_retry: false,
        });
        self.guest_fallback = Some(ResolveCompletion {
            generation: self.generation,
            original_url: stream.original_url.clone(),
            resume_from,
            request_id,
            outcome: Ok(stream),
            signed_in: false,
            signed_metadata: None,
            probed_tracks: None,
        });
    }

    /// The engine could not open the guest stream of `url`: the open goes on
    /// with the extractor that raced it, finished or still running, instead
    /// of starting over. False when no extractor is left to take it.
    pub fn fall_back_from_guest(&mut self, url: &str) -> bool {
        let serves_guest = self.guest_started
            && self.served.as_ref().is_some_and(|served| {
                served.guest
                    && resolved_stream_cache::page_key(&served.original_url)
                        == resolved_stream_cache::page_key(url)
            });
        if !serves_guest {
            return false;
        }
        self.discard_failed_guest();
        if let Some(ready) = self.guest_fallback.take() {
            self.ready = Some(ready);
        } else if self.active.is_none() {
            return false;
        } else if self.open_progress_step() == Some(UrlOpenStep::OpeningStream {}) {
            set_current_step(
                &self.current_step,
                UrlOpenStep::Resolve {
                    access: AccessStep::Default,
                },
                None,
            );
        }
        self.guest_started = false;
        self.guest_metadata = None;
        self.served = None;
        (self.notify)();
        true
    }

    /// Full extractor metadata that arrived after a direct guest stream began
    /// playback (chapters and poster), for shells that drive the resolver directly.
    pub fn take_guest_metadata(&mut self) -> Option<ResolvedUrlStream> {
        self.guest_metadata.take()
    }

    /// The page's full reply arrived while its direct stream plays.
    #[cfg(test)]
    pub(crate) fn set_guest_metadata(&mut self, page: ResolvedUrlStream) {
        self.guest_metadata = Some(page);
    }

    /// Current URL-open stage for shells that render loading progress directly
    /// (#1250). `None` when no URL open is in progress or after a terminal error.
    #[must_use]
    pub fn open_progress_step(&self) -> Option<UrlOpenStep> {
        self.current_step
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .map(|current| current.step)
    }

    /// Human-readable label for the current URL-open stage, formatted with the
    /// shared [`UrlOpenStep::progress_label`] copy (#1250).
    #[must_use]
    pub fn open_progress_label(&self) -> Option<String> {
        let current = (*self
            .current_step
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))?;
        Some(current.step.progress_label(
            current.attempts.map(|(attempt, _)| attempt),
            current.attempts.map(|(_, max)| max),
        ))
    }

    /// Remember the kept stream this open starts with and check, alongside
    /// playback, that YouTube still serves it.
    fn started_kept(&mut self, generation: u64, job: &Job, stream: &ResolvedUrlStream) {
        self.served = Some(Served {
            generation,
            original_url: job.original_url.clone(),
            format: job.format.clone(),
            guest: false,
            fresh: false,
            produced_by: None,
            account_epoch: None,
            refusal_retry: job.refusal_retry,
        });
        if job.video_id.is_none() {
            return;
        }
        self.check_alongside(generation, stream, youtube_access::probe_stream);
    }

    /// Check `stream` on a worker while it plays; [`Self::take_refused`]
    /// reports a refusal.
    fn check_alongside(
        &self,
        generation: u64,
        stream: &ResolvedUrlStream,
        check: fn(&ResolvedUrlStream) -> StreamCheck,
    ) {
        let stream = stream.clone();
        let inbox = Arc::clone(&self.check_inbox);
        let notify = Arc::clone(&self.notify);
        let _ = thread::Builder::new()
            .name(format!("okp-stream-check-{generation}"))
            .spawn(move || {
                let check = check(&stream);
                *inbox
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((generation, check));
                notify();
            });
    }

    /// The page to open again because YouTube refused the kept stream it
    /// started with (checked alongside playback). The next [`Self::start`] of
    /// it resolves afresh.
    pub fn take_refused(&mut self) -> Option<String> {
        self.poll_refusal(false, true)
    }

    pub(crate) fn take_refused_for_queue(&mut self, guest_queue: bool) -> Option<String> {
        // Session adopts the extractor on reopen so the replacement request
        // carries the latest seek position and its own cancellation ID.
        self.poll_refusal(guest_queue, false)
    }

    fn poll_refusal(&mut self, guest_queue: bool, hand_off: bool) -> Option<String> {
        let (generation, check) = self
            .check_inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()?;
        let served = self
            .served
            .as_ref()
            .filter(|s| s.generation == generation)?;
        if check == StreamCheck::Served {
            if served.guest
                && !guest_queue
                && !self.private
                && let Some(guest) = self.guest_stream.as_ref()
            {
                let kept = match self
                    .guest_fallback
                    .as_ref()
                    .and_then(|f| f.outcome.as_ref().ok())
                {
                    Some(full) => guest_with_metadata(guest.clone(), full),
                    None => guest.clone(),
                };
                self.streams
                    .insert(&served.original_url, &served.format, kept, unix_now());
                self.guest_cached = true;
            }
            return None;
        }
        if hand_off && served.guest {
            let url = served.original_url.clone();
            if self.fall_back_from_guest(&url) {
                return None;
            }
        }
        self.retry_served()
    }

    /// The engine could not play `url`'s kept stream: true when the page
    /// should be opened again, resolving afresh. A fresh stream is never
    /// retried this way; see [`Self::retry_after_engine_refusal`].
    pub fn retry_after_engine_failure(&mut self, url: &str) -> bool {
        self.serves(url).is_some_and(|served| !served.fresh) && self.retry_served().is_some()
    }

    /// The stream host refused `url`'s stream when the engine opened it
    /// (HTTP 403, 410 or 429 on the media or the separate audio URL), although
    /// it was resolved, and maybe checked, a moment ago (#1273). True when the
    /// page should be opened again: the refused stream leaves the
    /// resolved-stream cache, and the next [`Self::start`] of the page resolves
    /// it afresh, from the step after the one that gave the refused stream. A
    /// kept or guest stream resolves afresh as after any engine failure. Once
    /// per open: the refusal of a stream that was itself resolved again is
    /// final.
    pub fn retry_after_engine_refusal(&mut self, url: &str) -> bool {
        let Some(served) = self.serves(url) else {
            return false;
        };
        // A refused signed-in stream must never be retried with a different identity.
        if served.produced_by == Some(AccessStep::SignedIn)
            && (served.account_epoch != Some(self.account_epoch) || !self.account_open(url))
        {
            return false;
        }
        if served.refusal_retry {
            okp_core::open_trace::mark("stream refused again after a re-resolve: giving up");
            return false;
        }
        if !served.fresh {
            return self.retry_served().is_some();
        }
        let Some(served) = self.served.take() else {
            return false;
        };
        okp_core::open_trace::mark("stream refused by the host: resolving afresh");
        self.streams.remove(&served.original_url, &served.format);
        self.retry_hint = Some(RetryHint {
            page: resolved_stream_cache::page_key(&served.original_url),
            fresh: true,
            start: AccessStep::after_engine_refusal(served.produced_by),
            account_epoch: served.account_epoch,
            refusal_retry: true,
            allow_ephemeral: served.account_epoch.is_none(),
        });
        true
    }

    fn serves(&self, url: &str) -> Option<&Served> {
        self.served.as_ref().filter(|served| {
            resolved_stream_cache::page_key(&served.original_url)
                == resolved_stream_cache::page_key(url)
        })
    }

    /// A fresh stream can still be truncated during playback. The session
    /// allows one recovery per open, bypassing the cache and the guest race.
    pub(crate) fn retry_interrupted_vod(&mut self, url: &str) -> bool {
        let Some(served) = self.serves(url) else {
            return false;
        };
        if !okp_core::youtube_open::is_youtube_url(url) || !served.fresh || served.refusal_retry {
            return false;
        }
        if served.produced_by == Some(AccessStep::SignedIn) {
            return self.retry_after_engine_refusal(url);
        }
        self.forget_refused_stream(url);
        self.served = None;
        self.retry_hint = Some(RetryHint {
            page: resolved_stream_cache::page_key(url),
            fresh: true,
            start: AccessStep::Default,
            account_epoch: None,
            refusal_retry: true,
            allow_ephemeral: false,
        });
        true
    }

    pub(crate) fn forget_refused_stream(&mut self, url: &str) {
        if !self.private {
            self.streams.remove(url, &self.select_format_for(url));
        }
    }

    /// A successful initial range check does not guarantee a later seek.
    /// Never hand the same failing URL pair straight back to the engine.
    fn discard_failed_guest(&mut self) {
        let Some(served) = &self.served else { return };
        let (url, format) = (&served.original_url, &served.format);
        if !std::mem::take(&mut self.guest_cached) {
            return;
        }
        self.streams.remove(url, format);
        if !self.private
            && let Some(Ok(full)) = self.guest_fallback.as_ref().map(|f| &f.outcome)
        {
            self.streams.insert(url, format, full.clone(), unix_now());
        }
    }

    fn retry_served(&mut self) -> Option<String> {
        self.discard_failed_guest();
        let served = self.served.take()?;
        self.guest_stream = None;
        if served.guest
            && !self.private
            && let Some(active) = self.active.take()
            && active.generation == served.generation
            && !active.executable.as_os_str().is_empty()
        {
            self.carried_race = Some(CarriedRace {
                page_key: resolved_stream_cache::page_key(&served.original_url),
                format: served.format.clone(),
                executable: active.executable.clone(),
                generation: active.generation,
                active: Some(active),
                inbox: Arc::clone(&self.inbox),
                updates: Arc::clone(&self.updates),
            });
        }
        if !served.guest {
            self.streams.remove(&served.original_url, &served.format);
        }
        self.retry_hint = Some(RetryHint {
            page: resolved_stream_cache::page_key(&served.original_url),
            fresh: !served.guest,
            start: AccessStep::Default,
            account_epoch: None,
            refusal_retry: true,
            allow_ephemeral: !served.guest,
        });
        Some(served.original_url)
    }

    /// After a bot wall: ask the shell for the next step's material, or end
    /// the chain with what was tried.
    fn advance(
        &mut self,
        generation: u64,
        job: Job,
        verification_timed_out: bool,
    ) -> Option<ResolveCompletion> {
        let next = if job.file_signed_fallback {
            let mut fallback = job;
            fallback.file_signed_fallback = false;
            fallback.max_attempts = fallback.tried.len() + 1;
            self.spawn_with(
                fallback,
                AccessStep::AlternativeClients,
                AccessMaterial::default(),
                SpawnExtras {
                    suppress_external_cookies: true,
                    ..SpawnExtras::default()
                },
            );
            return None;
        } else if !self.web_view || job.video_id.is_none() {
            None
        } else if !job.asked_po_token && !job.tried.contains(&AccessStep::PoToken) {
            Some(Awaiting::PoToken)
        } else if !self.private
            && !self.cookies_withheld
            && !job.asked_cookies
            && !job.tried.contains(&AccessStep::SignedIn)
            && youtube_access::is_account_video(&job.original_url)
            && !self.account_connected
            && self.trusted_extractor(&job.executable)
        {
            Some(Awaiting::Cookies)
        } else {
            None
        };
        let Some(awaiting) = next else {
            if verification_timed_out {
                let step =
                    TimedUrlStep::new(job.request_id, UrlOpenStep::VerificationTimedOut {}, None);
                publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
            }
            let sign_in = self.sign_in_offer(&job);
            let detail = job
                .bot_wall_detail
                .clone()
                .unwrap_or_else(|| "YouTube bot check".to_owned());
            return Some(completion(
                generation,
                &job,
                Err(UrlResolveError::BotWall {
                    detail,
                    tried: job.tried.clone(),
                    sign_in,
                }),
            ));
        };
        self.wait_for_access(generation, job, awaiting, verification_timed_out);
        None
    }

    fn wait_for_access(
        &mut self,
        generation: u64,
        mut job: Job,
        awaiting: Awaiting,
        verification_timed_out: bool,
    ) {
        let event = match awaiting {
            Awaiting::Account => YoutubeAccessEvent::AccountCookies { generation },
            Awaiting::PoToken => {
                job.asked_po_token = true;
                YoutubeAccessEvent::MintPoToken {
                    video_id: job.video_id.clone().unwrap_or_default(),
                }
            }
            Awaiting::Cookies => {
                job.asked_cookies = true;
                YoutubeAccessEvent::ExportCookies {}
            }
        };
        let step = TimedUrlStep::new(
            job.request_id,
            match awaiting {
                Awaiting::PoToken => UrlOpenStep::WaitingForVerification {},
                Awaiting::Cookies if verification_timed_out => UrlOpenStep::VerificationTimedOut {},
                Awaiting::Account | Awaiting::Cookies => UrlOpenStep::CheckingSignIn {},
            },
            Some((job.tried.len() + 1, job.max_attempts)),
        );
        set_current_step(
            &self.current_step,
            step.progress.step,
            Some((job.tried.len() + 1, job.max_attempts)),
        );
        publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
        self.access_events.push(event);
        // A guest web view can keep minting after the current open moves on.
        // A late token goes into the usual per-video cache for another open.
        let budget = match awaiting {
            Awaiting::Account => ACCOUNT_STORE_TIMEOUT,
            Awaiting::PoToken => PO_TOKEN_OPEN_BUDGET,
            Awaiting::Cookies => SHELL_ANSWER_TIMEOUT,
        };
        self.pending = Some(Pending {
            generation,
            job,
            awaiting,
            deadline: Instant::now() + budget,
        });
        // Wake the session once the answer is overdue, so a silent shell
        // cannot leave the source opening forever.
        let notify = Arc::clone(&self.notify);
        let _ = thread::Builder::new()
            .name("okp-youtube-access-deadline".to_owned())
            .spawn(move || {
                thread::sleep(budget + Duration::from_millis(50));
                notify();
            });
    }

    /// Whether the last lookup left out the cookies that the viewer has set up, because a
    /// private session was on during it. A retry uses them.
    #[must_use]
    pub fn sign_in_left_out(&self) -> bool {
        !self.private && self.cookies_withheld && self.external_cookies.is_some()
    }

    fn sign_in_offer(&self, job: &Job) -> SignInOffer {
        if job.video_id.is_none() {
            return SignInOffer::Unavailable;
        }
        if self.web_view {
            if self.private {
                SignInOffer::PrivateSession
            } else if job.tried.contains(&AccessStep::SignedIn) {
                SignInOffer::AlreadySignedIn
            } else if self.cookies_withheld
                && self.account_open(&job.original_url)
                && self.trusted_extractor(&job.executable)
            {
                SignInOffer::LeftOut
            } else if job.asked_cookies
                && self.account_open(&job.original_url)
                && self.trusted_extractor(&job.executable)
            {
                SignInOffer::AccountUnavailable
            } else if self.account_connected
                || !youtube_access::is_account_video(&job.original_url)
                || !self.trusted_extractor(&job.executable)
            {
                SignInOffer::Unavailable
            } else {
                SignInOffer::Offered
            }
        } else if self.settings_recovery {
            if self.private {
                SignInOffer::PrivateSession
            } else if job.tried.contains(&AccessStep::SignedIn) {
                SignInOffer::AlreadySignedIn
            } else if self.sign_in_left_out() {
                SignInOffer::LeftOut
            } else {
                SignInOffer::ConfigureSettings
            }
        } else {
            SignInOffer::Unavailable
        }
    }

    /// Apply a `youtube_access` command. `Err` names a malformed one.
    pub fn access_action(&mut self, action: &YoutubeAccessAction) -> Result<(), String> {
        match action {
            YoutubeAccessAction::Configure {
                web_view,
                managed_yt_dlp,
            } => {
                if !web_view {
                    self.clear_account_ejs_disk_cache();
                }
                self.configure_access(*web_view, *managed_yt_dlp);
                Ok(())
            }
            YoutubeAccessAction::Account { connected } => {
                // Re-authentication invalidates the previous connection too.
                self.cancel_account();
                self.clear_standby();
                self.clear_ejs_brokers();
                if !*connected {
                    self.clear_account_ejs_disk_cache();
                }
                self.account_connected = *connected && self.web_view;
                self.binary_warm_allowed
                    .store(self.binary_prewarm_eligible(), Ordering::Release);
                self.carried_race = None;
                self.clear_recovery_hint();
                self.cancel_prefetch();
                self.cancel_queue_prefetch();
                if self.account_connected
                    && !self.installing_managed_tools()
                    && self.binary_prewarm_eligible()
                    && self.external_cookies.is_none()
                    && !self.has_session_po_token()
                    && !self
                        .managed
                        .iter()
                        .any(|tool| tool.check_due(unix_now(), managed_tools::CHECK_INTERVAL))
                    && let Some(exe) = self
                        .managed
                        .iter()
                        .find(|t| t.spec().name == "yt-dlp")
                        .and_then(ManagedTool::installed)
                {
                    let _ = self.resolve_ejs_broker(&exe, true);
                } else if !self.account_connected {
                    self.maybe_replenish_standby();
                }
                Ok(())
            }
            YoutubeAccessAction::AccountCookies {
                generation,
                cookies,
            } => {
                if *generation != self.generation {
                    return Ok(());
                }
                let Some(pending) = self.take_pending(Awaiting::Account, None) else {
                    return Ok(());
                };
                let job = pending.job;
                if !self.account_open(&job.original_url) || !self.trusted_extractor(&job.executable)
                {
                    self.ready = Some(completion(
                        self.generation,
                        &job,
                        Err(UrlResolveError::Cancelled),
                    ));
                    (self.notify)();
                } else if cookies.is_empty() && !job.refusal_retry {
                    // No account attempt was made. An empty read skips only
                    // this open and never demotes a signed stream on retry.
                    self.start_with_account(
                        job.executable,
                        job.original_url,
                        job.resume_from,
                        job.request_id,
                        SignIn::NoAccount,
                    );
                    publish_update(
                        &self.updates,
                        UrlOpenUpdate::AccountUnavailable,
                        &self.notify,
                    );
                } else if youtube_access::has_youtube_sign_in(cookies, unix_now()) {
                    self.start_signed_in(job, cookies);
                } else {
                    self.ready = Some(completion(
                        self.generation,
                        &job,
                        Err(UrlResolveError::Failed {
                            detail: "Check the YouTube sign-in in Settings.".to_owned(),
                        }),
                    ));
                    (self.notify)();
                }
                Ok(())
            }
            YoutubeAccessAction::PoToken {
                video_id,
                visitor_data,
                content_token,
                session_token,
                lifetime_seconds,
            } => {
                let token = PoToken {
                    video_id: video_id.clone(),
                    visitor_data: visitor_data.clone(),
                    content_token: content_token.clone(),
                    session_token: session_token.clone(),
                }
                .validated()
                .ok_or_else(|| "the PO token is malformed".to_owned())?;
                self.po_tokens.insert(
                    token.clone(),
                    Duration::from_secs(*lifetime_seconds),
                    Instant::now(),
                );
                if let Some(pending) = self.take_pending(Awaiting::PoToken, Some(video_id)) {
                    self.spawn(
                        pending.job,
                        AccessStep::PoToken,
                        AccessMaterial {
                            po_token: Some(token),
                            ..AccessMaterial::default()
                        },
                    );
                }
                Ok(())
            }
            YoutubeAccessAction::PoTokenUnavailable { video_id } => {
                if let Some(pending) = self.take_pending(Awaiting::PoToken, Some(video_id)) {
                    self.ready = self.advance(pending.generation, pending.job, false);
                    (self.notify)();
                }
                Ok(())
            }
            YoutubeAccessAction::Cookies { cookies } => {
                let Some(pending) = self.take_pending(Awaiting::Cookies, None) else {
                    return Ok(());
                };
                if self.private
                    || self.cookies_withheld
                    || self.account_connected
                    || !self.trusted_extractor(&pending.job.executable)
                    || !youtube_access::has_youtube_sign_in(cookies, unix_now())
                {
                    // Private, or not signed in: the card says so instead.
                    self.ready = self.advance(pending.generation, pending.job, false);
                    (self.notify)();
                } else {
                    self.start_signed_in(pending.job, cookies);
                }
                Ok(())
            }
        }
    }

    fn start_signed_in(&mut self, job: Job, cookies: &[WebCookie]) {
        let account: Vec<WebCookie> = cookies
            .iter()
            .filter(|cookie| youtube_access::is_account_cookie_domain(&cookie.domain))
            .cloned()
            .collect();
        self.account_job = Some(job.clone());
        let account_active = self.account_connected || self.file_cookies_scope();
        let direct_signed = if account_active
            && !self.private
            && (self.external_cookies.is_none() || self.file_cookies_scope())
            && !self.has_session_po_token()
            && job.format == url_resolver::DEFAULT_YTDL_FORMAT
            && self.managed_directory_extractor(&job.executable)
            && !self.installing_managed_tools()
            && youtube_access::is_managed_vod_target(&job.original_url, &job.format)
            && !account.is_empty()
        {
            self.resolve_ejs_broker(&job.executable, true)
                .map(|broker| DirectSignedTask {
                    player: Arc::clone(&self.direct_signed_player),
                    cache: Arc::clone(&self.signed_player_cache),
                    cache_dir: self.account_ejs_cache_dir(),
                    broker,
                    cookies: account.clone(),
                })
        } else {
            None
        };
        self.spawn_with(
            job,
            AccessStep::SignedIn,
            AccessMaterial {
                cookies: Some(account),
                ..AccessMaterial::default()
            },
            SpawnExtras {
                direct_signed,
                ..SpawnExtras::default()
            },
        );
    }

    fn take_pending(&mut self, awaiting: Awaiting, video_id: Option<&String>) -> Option<Pending> {
        let pending = self.pending.as_ref()?;
        if pending.awaiting != awaiting
            || pending.generation != self.generation
            || video_id.is_some_and(|id| pending.job.video_id.as_ref() != Some(id))
        {
            return None;
        }
        self.pending.take()
    }

    /// The live PO tokens held (tests).
    #[must_use]
    pub fn cached_po_tokens(&self) -> usize {
        self.po_tokens.len()
    }

    /// The managed copy's path, when the shell turned it on.
    #[must_use]
    pub fn managed_executable(&self) -> Option<&Path> {
        self.config.managed_executable.as_deref()
    }
}

fn set_current_step(
    slot: &Mutex<Option<CurrentOpenStep>>,
    step: UrlOpenStep,
    attempts: Option<(usize, usize)>,
) {
    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(CurrentOpenStep { step, attempts });
}

fn clear_current_step(slot: &Mutex<Option<CurrentOpenStep>>) {
    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

fn publish_update(updates: &Mutex<Vec<UrlOpenUpdate>>, update: UrlOpenUpdate, notify: &Notify) {
    updates
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(update);
    notify();
}

fn finish_worker(
    inbox: &Mutex<Option<WorkerResult>>,
    control: &ResolveControl,
    notify: &Notify,
    result: WorkerResult,
) {
    let mut slot = inbox
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !control.is_cancelled() {
        *slot = Some(result);
    }
    drop(slot);
    notify();
}

fn guest_with_metadata(
    mut guest: ResolvedUrlStream,
    full: &ResolvedUrlStream,
) -> ResolvedUrlStream {
    if full
        .title
        .as_deref()
        .is_some_and(youtube_access::is_video_title)
    {
        guest.title.clone_from(&full.title);
    }
    if let Some(details) = full.youtube.clone() {
        if let Some(existing) = &mut guest.youtube {
            existing.update_details(details);
        } else {
            guest.youtube = Some(details);
        }
    }
    if !full.chapters.is_empty() {
        guest.chapters.clone_from(&full.chapters);
    }
    if full.storyboard.is_some() {
        guest.storyboard.clone_from(&full.storyboard);
    }
    if full.storyboard_timeline.is_some() {
        guest
            .storyboard_timeline
            .clone_from(&full.storyboard_timeline);
    }
    if full.thumbnail_url.is_some() {
        guest.thumbnail_url.clone_from(&full.thumbnail_url);
    }
    guest
}

fn completion(
    generation: u64,
    job: &Job,
    outcome: Result<ResolvedUrlStream, UrlResolveError>,
) -> ResolveCompletion {
    completion_with_probe(generation, job, outcome, None)
}

fn completion_with_probe(
    generation: u64,
    job: &Job,
    outcome: Result<ResolvedUrlStream, UrlResolveError>,
    probed_tracks: Option<okp_core::youtube_stream::ProbedVodTracks>,
) -> ResolveCompletion {
    ResolveCompletion {
        generation,
        original_url: job.original_url.clone(),
        resume_from: job.resume_from,
        request_id: job.request_id,
        outcome,
        signed_in: job.tried.contains(&AccessStep::SignedIn),
        signed_metadata: None,
        probed_tracks,
    }
}

/// The application-log line for a failed `yt-dlp` lookup: the failure class
/// and the sanitized reason (#1251). A cancelled lookup is not a failure.
#[must_use]
pub fn extractor_failure_log_line(context: &str, error: &UrlResolveError) -> Option<String> {
    if matches!(error, UrlResolveError::Cancelled) {
        return None;
    }
    Some(format!("{context}: {}", error.log_line()))
}

fn log_extractor_failure(context: &str, error: &UrlResolveError) {
    if let Some(line) = extractor_failure_log_line(context, error) {
        eprintln!("{line}");
        #[cfg(test)]
        LOGGED_FAILURES.with(|logged| logged.borrow_mut().push(line));
    }
}

#[cfg(test)]
thread_local! {
    /// The failure lines this thread logged, for tests.
    static LOGGED_FAILURES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn store_standby_if_allowed(
    key: &url_resolver::StandbyKey,
    standby: &url_resolver::SharedStandby,
    allowed: &AtomicBool,
) {
    if !allowed.load(Ordering::Acquire) {
        return;
    }
    let Some(worker) = url_resolver::StandbyYtDlp::spawn(key.clone()) else {
        return;
    };
    let mut guard = standby
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if allowed.load(Ordering::Acquire) {
        *guard = Some(worker);
    } else {
        drop(worker);
    }
}

fn standby_key_for_installed(
    managed: &[ManagedTool],
    executable: &Path,
    yt_dlp_cache_dir: Option<&Path>,
    deno_cache_dir: Option<&Path>,
    recovery_first: bool,
    ejs_broker: Option<&okp_core::youtube_ejs::EjsBroker>,
) -> Option<url_resolver::StandbyKey> {
    let is_zip_dir = managed.iter().any(|tool| {
        tool.spec().name == "yt-dlp"
            && matches!(
                tool.spec().packaging,
                managed_tools::Packaging::ZipDir { .. }
            )
            && tool.installed().as_deref() == Some(executable)
    });
    if !is_zip_dir {
        return None;
    }
    let (js_runtime, extra_env) = if let Some(broker) = ejs_broker {
        (
            youtube_access::js_runtime_args(broker.shim_path()),
            broker.env_vars(yt_dlp_cache_dir.is_some(), true),
        )
    } else {
        let deno = managed
            .iter()
            .find(|tool| tool.spec().name == "deno")
            .and_then(ManagedTool::installed)?;
        (youtube_access::js_runtime_args(&deno), Vec::new())
    };
    Some(youtube_access::public_vod_standby_key(
        executable,
        url_resolver::DEFAULT_YTDL_FORMAT,
        yt_dlp_cache_dir,
        deno_cache_dir,
        &js_runtime,
        &extra_env,
        recovery_first,
    ))
}

fn warm_tools_and_standby(
    tools: &[(bool, PathBuf)],
    deno_dir: Option<&Path>,
    standby_key: Option<&url_resolver::StandbyKey>,
    standby: &url_resolver::SharedStandby,
    standby_allowed: &AtomicBool,
    binary_allowed: &AtomicBool,
) {
    if !binary_allowed.load(Ordering::Acquire) || !standby_allowed.load(Ordering::Acquire) {
        return;
    }
    thread::scope(|scope| {
        for (is_deno, exe) in tools {
            scope.spawn(move || {
                if !binary_allowed.load(Ordering::Acquire)
                    || !standby_allowed.load(Ordering::Acquire)
                {
                    return;
                }
                if *is_deno {
                    if let Some(dir) = deno_dir {
                        let _ =
                            managed_tools::warm_up_deno(exe, Some(dir), Duration::from_secs(30));
                    }
                } else if standby_key.is_none() {
                    let _ = managed_tools::warm_up(exe, Duration::from_secs(30));
                }
            });
        }
        if let Some(key) = standby_key {
            scope.spawn(move || {
                if standby_allowed.load(Ordering::Acquire) {
                    store_standby_if_allowed(key, standby, standby_allowed);
                }
            });
        }
    });
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Drop for SessionUrlResolver {
    fn drop(&mut self) {
        self.cancel();
        self.cancel_queue_prefetch();
        self.clear_ejs_brokers();
        self.clear_standby();
    }
}

fn urls_match_for_prefetch(left: &str, right: &str) -> bool {
    okp_core::url_start::url_identity(left) == okp_core::url_start::url_identity(right)
}

#[cfg(all(test, unix))]
pub(crate) use tests::{SignedLoopback, SignedNextReply, signed_loopback, signed_test_cookies};

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::WAIT_LIMIT;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const ACCOUNT_PAGE: &str = "https://youtu.be/fixture0001";

    fn connected_resolver(exe: &Path) -> SessionUrlResolver {
        okp_test_fixtures::write_executable(
            exe,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *"--ignore-config"*"--no-cache-dir"*"--cookies"*) echo signed >> calls ;;
  *) echo guest >> calls ;;
esac
if [ -f refuse ]; then
  echo "ERROR: [youtube] fixture0001: Sign in to confirm you're not a bot." >&2
  exit 1
fi
printf '{"title":"Requested","duration":50,"url":"http://127.0.0.1:9/movie.mp4?expire=4102444800"}'
"#,
        );
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.to_path_buf());
        resolver.set_cookie_dir(exe.with_file_name("cookies"));
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        resolver
    }

    fn ask_account(resolver: &mut SessionUrlResolver, exe: &Path, id: u64) -> u64 {
        resolver.start(exe.to_owned(), ACCOUNT_PAGE.to_owned(), Some(31.0), id);
        let events = resolver.take_access_events();
        let [YoutubeAccessEvent::AccountCookies { generation }] = events.as_slice() else {
            panic!("the local sign-in should be requested before extraction");
        };
        *generation
    }

    fn answer_account(resolver: &mut SessionUrlResolver, generation: u64) {
        resolver
            .access_action(&YoutubeAccessAction::AccountCookies {
                generation,
                cookies: vec![WebCookie {
                    name: "SAPISID".to_owned(),
                    value: "fixture".to_owned(),
                    domain: ".youtube.com".to_owned(),
                    path: "/".to_owned(),
                    secure: true,
                    http_only: true,
                    expires: None,
                }],
            })
            .unwrap();
    }

    #[test]
    fn connected_account_uses_only_one_signed_attempt_and_keeps_position() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected");
        let exe = directory.path().join("yt-dlp");
        let calls = directory.path().join("calls");
        let mut resolver = connected_resolver(&exe);
        let guest = Arc::new(AtomicBool::new(false));
        let attempted = Arc::clone(&guest);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| {
            attempted.store(true, Ordering::Release);
            None
        }));
        resolver.prefetch(Some(ACCOUNT_PAGE));
        resolver.prefetch_queue(Some(ACCOUNT_PAGE));
        assert!(resolver.dialog_prefetch_url().is_none());
        assert!(resolver.queue_prefetch_url().is_none());
        let generation = ask_account(&mut resolver, &exe, 42);
        assert!(!calls.exists());
        answer_account(&mut resolver, generation);
        let done = wait_for(|| resolver.poll());
        assert!(done.signed_in && done.probed_tracks.is_none());
        assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Requested"));
        assert_eq!(done.request_id, 42);
        assert_eq!(done.resume_from, Some(31.0));
        assert!(!guest.load(Ordering::Acquire));
        assert_eq!(fs::read_to_string(&calls).unwrap(), "signed\n");
        assert_eq!(resolver.cached_streams(), 0);
        assert!(resolver.retry_after_engine_refusal(ACCOUNT_PAGE));
        let retry = ask_account(&mut resolver, &exe, 43);
        assert_ne!(generation, retry);
        answer_account(&mut resolver, generation);
        assert!(resolver.pending.is_some());
        answer_account(&mut resolver, retry);
        let done = wait_for(|| resolver.poll());
        assert!(done.outcome.is_ok());
        assert_eq!(done.resume_from, Some(31.0));
        assert!(!resolver.retry_after_engine_refusal(ACCOUNT_PAGE));
        assert!(!guest.load(Ordering::Acquire));
        assert_eq!(fs::read_to_string(&calls).unwrap(), "signed\nsigned\n");
        assert_eq!(
            fs::read_dir(exe.with_file_name("cookies")).unwrap().count(),
            0
        );
    }

    #[test]
    fn connected_account_refusal_does_not_retry_as_a_guest() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-refusal");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        fs::write(directory.path().join("refuse"), "").unwrap();
        let generation = ask_account(&mut resolver, &exe, 3);
        answer_account(&mut resolver, generation);
        let done = wait_for(|| resolver.poll());
        let Err(UrlResolveError::BotWall { tried, sign_in, .. }) = done.outcome else {
            panic!("the account refusal was lost");
        };
        assert_eq!(tried, [AccessStep::SignedIn]);
        assert_eq!(sign_in, SignInOffer::AlreadySignedIn);
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "signed\n"
        );
    }

    #[test]
    fn connected_account_rejects_stale_sign_out_and_private_replies() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-private");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        let stale = ask_account(&mut resolver, &exe, 1);
        let current = ask_account(&mut resolver, &exe, 2);
        answer_account(&mut resolver, stale);
        assert!(resolver.pending.is_some());
        resolver.set_private(true);
        resolver.set_private(false);
        answer_account(&mut resolver, current);
        let done = wait_for(|| resolver.poll());
        assert!(done.outcome.is_ok() && !done.signed_in);
        assert_eq!((done.request_id, done.resume_from), (2, Some(31.0)));
        // The reply with the sign-in is refused also after the open without it is over.
        for reply in [stale, current] {
            answer_account(&mut resolver, reply);
        }
        thread::sleep(Duration::from_millis(100));
        assert!(resolver.poll().is_none() && resolver.active.is_none());
        let calls = fs::read_to_string(directory.path().join("calls")).unwrap();
        assert_eq!(calls, "guest\n", "nothing ran with the sign-in");
        fs::remove_file(directory.path().join("calls")).unwrap();
        let generation = ask_account(&mut resolver, &exe, 3);
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: false })
            .unwrap();
        answer_account(&mut resolver, generation);
        assert!(matches!(
            resolver.poll().unwrap().outcome,
            Err(UrlResolveError::Cancelled)
        ));
        assert!(!directory.path().join("calls").exists());
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        resolver.set_private(true);
        resolver.start(exe, ACCOUNT_PAGE.to_string(), None, 4);
        assert!(wait_for(|| resolver.poll()).outcome.is_ok());
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "guest\n"
        );
    }

    #[test]
    fn connected_account_gone_before_open_keeps_guest_playback_fast() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-empty");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        let generation = ask_account(&mut resolver, &exe, 4);
        resolver
            .access_action(&YoutubeAccessAction::AccountCookies {
                generation,
                cookies: Vec::new(),
            })
            .unwrap();
        let done = wait_for(|| resolver.poll());
        assert_eq!(done.resume_from, Some(31.0));
        assert!(done.outcome.is_ok());
        assert_eq!(resolver.cached_streams(), 1);
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "guest\n"
        );
        let fresh = ask_account(&mut resolver, &exe, 5);
        answer_account(&mut resolver, fresh);
        assert!(wait_for(|| resolver.poll()).outcome.is_ok());
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "guest\nsigned\n"
        );
    }

    #[test]
    fn signed_in_external_cookies_file_opens_signed_in_first_and_falls_back_to_public() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-ext-cookie-file");
        let exe = directory.path().join("yt-dlp");
        let cookie_file = directory.path().join("youtube-cookies.txt");
        fs::write(
            &cookie_file,
            "# Netscape HTTP Cookie File\n\
             .youtube.com\tTRUE\t/\tTRUE\t4102444800\tSAPISID\tfixture\n",
        )
        .unwrap();
        okp_test_fixtures::write_executable(
            &exe,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *--cookies*)
    echo signed >> calls
    echo "ERROR: [youtube] fixture0001: Sign in to confirm you're not a bot." >&2
    exit 1
    ;;
  *web_embedded*)
    echo alt >> calls
    printf '{"title":"Alternative","duration":50,"url":"http://127.0.0.1:9/movie.mp4?expire=4102444800"}'
    exit 0
    ;;
  *)
    echo default >> calls
    echo "ERROR: [youtube] fixture0001: Sign in to confirm you're not a bot." >&2
    exit 1
    ;;
esac
"#,
        );
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.to_path_buf());
        resolver.set_cookie_dir(directory.path().join("cookies"));
        resolver.set_external_cookies(Some(ExternalCookies::File(cookie_file)));
        resolver.resolve_guest = Some(Arc::new(|_, _, _| None));

        resolver.start(exe, ACCOUNT_PAGE.to_string(), None, 7);
        let done = wait_for(|| resolver.poll());
        assert!(done.outcome.is_ok(), "{:?}", done.outcome);
        assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Alternative"));
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "signed\nalt\n"
        );
    }

    /// `yt-dlp` that hangs with cookies and tells so, and whose public clients open the video.
    fn hangs_with_cookies(directory: &Path, public: &str) -> PathBuf {
        let exe = directory.join("yt-dlp");
        okp_test_fixtures::write_executable(
            &exe,
            format!(
                r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *--cookies*) echo $$ > signed; echo signed >> calls; exec sleep 600 ;;
esac
echo public >> calls
{public}
"#
            ),
        );
        exe
    }

    const OPENS: &str = r#"printf '{"title":"Public","duration":50,"url":"http://127.0.0.1:9/movie.mp4?expire=4102444800"}'"#;
    const REFUSES: &str =
        "echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2; exit 1";

    /// The run with cookies has begun. Its process number.
    fn signed_run(directory: &Path) -> libc::pid_t {
        wait_for(|| {
            let pid = fs::read_to_string(directory.join("signed")).ok()?;
            pid.trim().parse().ok()
        })
    }

    fn wait_until_gone(pid: libc::pid_t) {
        wait_for(|| (unsafe { libc::kill(pid, 0) } != 0).then_some(()));
    }

    #[test]
    fn a_private_session_stops_a_run_with_the_cookies_file_and_the_video_opens_without_it() {
        for ends_at_once in [false, true] {
            let directory = okp_test_fixtures::unique_temp_dir("okp-private-cookie-file");
            let exe = hangs_with_cookies(directory.path(), OPENS);
            let cookie_file = directory.path().join("youtube-cookies.txt");
            fs::write(
                &cookie_file,
                "# Netscape HTTP Cookie File\n\
                 .youtube.com\tTRUE\t/\tTRUE\t4102444800\tSAPISID\tfixture\n",
            )
            .unwrap();
            let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
            resolver.configure_access(false, false);
            resolver.config.managed_executable = Some(exe.clone());
            resolver.set_cookie_dir(directory.path().join("cookies"));
            resolver.set_external_cookies(Some(ExternalCookies::File(cookie_file)));
            resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
            resolver.resolve_guest_ephemeral = Some(Arc::new(|_, _, _| None));

            resolver.start(exe, ACCOUNT_PAGE.to_owned(), Some(31.0), 7);
            let pid = signed_run(directory.path());
            resolver.set_private(true);
            if ends_at_once {
                resolver.set_private(false);
            }
            wait_until_gone(pid);
            let done = wait_for(|| resolver.poll());
            assert!(!done.signed_in);
            assert_eq!((done.request_id, done.resume_from), (7, Some(31.0)));
            assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Public"));
            let calls = fs::read_to_string(directory.path().join("calls")).unwrap();
            assert_eq!(calls, "signed\npublic\n");
        }
    }

    #[test]
    fn a_private_session_stops_the_connected_account_and_the_video_opens_without_it() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-account-run");
        let mut resolver = connected_resolver(&directory.path().join("yt-dlp"));
        let exe = hangs_with_cookies(directory.path(), OPENS);
        resolver.resolve_guest_ephemeral = Some(Arc::new(|_, _, _| None));
        let generation = ask_account(&mut resolver, &exe, 7);
        answer_account(&mut resolver, generation);
        let pid = signed_run(directory.path());
        resolver.set_private(true);
        wait_until_gone(pid);
        let done = wait_for(|| resolver.poll());
        assert!(!done.signed_in && done.outcome.is_ok());
        assert_eq!((done.request_id, done.resume_from), (7, Some(31.0)));
    }

    #[test]
    fn a_result_found_with_cookies_is_dropped_when_a_private_session_begins_before_it_is_used() {
        for account in [false, true] {
            for ends_at_once in [false, true] {
                let directory = okp_test_fixtures::unique_temp_dir("okp-private-late-result");
                let exe = directory.path().join("yt-dlp");
                let mut resolver = connected_resolver(&exe);
                resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
                resolver.resolve_guest_ephemeral = Some(Arc::new(|_, _, _| None));
                // Only the first run without cookies is refused.
                okp_test_fixtures::write_executable(
                    &exe,
                    r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *--cookies*) echo signed >> calls; title=Signed ;;
  *)
    echo public >> calls; title=Public
    if [ -e refuse-once ]; then
      rm refuse-once
      echo 'ERROR: [youtube] fixture0001: Sign in to confirm your age.' >&2
      exit 1
    fi ;;
esac
printf '{"title":"%s","duration":50,"url":"http://127.0.0.1:9/movie.mp4?expire=4102444800"}' "$title"
"#,
                );
                if account {
                    let generation = ask_account(&mut resolver, &exe, 7);
                    answer_account(&mut resolver, generation);
                } else {
                    fs::write(directory.path().join("refuse-once"), "").unwrap();
                    resolver
                        .access_action(&YoutubeAccessAction::Account { connected: false })
                        .unwrap();
                    let firefox = ExternalCookies::Browser("firefox".to_owned());
                    resolver.set_external_cookies(Some(firefox));
                    resolver.start(exe, ACCOUNT_PAGE.to_owned(), Some(31.0), 7);
                }
                wait_for(|| resolver.inbox.lock().unwrap().is_some().then_some(()));
                resolver.set_private(true);
                if ends_at_once {
                    resolver.set_private(false);
                }
                let done = wait_for(|| resolver.poll());
                assert!(!done.signed_in);
                assert_eq!((done.request_id, done.resume_from), (7, Some(31.0)));
                assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Public"));
                let calls = fs::read_to_string(directory.path().join("calls")).unwrap();
                assert_eq!(calls.matches("signed").count(), 1, "{calls}");
                assert!(calls.ends_with("signed\npublic\n"), "{calls}");
            }
        }
    }

    /// A guest stream plays, and the extractor needed the viewer's cookies for its answer.
    fn guest_before_a_signed_in_answer(directory: &Path) -> SessionUrlResolver {
        let exe = directory.join("yt-dlp");
        // Only the first run without cookies is refused.
        okp_test_fixtures::write_executable(
            &exe,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *--cookies*) echo signed >> calls; title=Signed ;;
  *)
    echo public >> calls; title=Public
    if [ ! -e refused ]; then
      : > refused
      echo 'ERROR: [youtube] fixture0001: Sign in to confirm your age.' >&2
      exit 1
    fi ;;
esac
printf '{"title":"%s","duration":50,"url":"http://127.0.0.1:9/movie.mp4?expire=4102444800"}' "$title"
"#,
        );
        let reply = r#"{"title":"Guest","duration":50,"url":"http://127.0.0.1:9/guest.mp4"}"#;
        let guest = okp_core::url_resolver::parse_yt_dlp_json(reply, ACCOUNT_PAGE).unwrap();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(guest.clone())));
        resolver.resolve_guest_ephemeral = Some(Arc::new(|_, _, _| None));
        resolver.start(exe, ACCOUNT_PAGE.to_owned(), Some(31.0), 7);
        let first = wait_for(|| resolver.poll());
        assert_eq!(first.outcome.unwrap().title.as_deref(), Some("Guest"));
        wait_for(|| {
            assert!(resolver.poll().is_none());
            resolver.guest_fallback.is_some().then_some(())
        });
        assert!(resolver.guest_fallback.as_ref().unwrap().signed_in);
        resolver
    }

    #[test]
    fn a_signed_in_answer_behind_a_guest_stream_is_dropped_when_a_private_session_begins() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-fallback");
        let mut resolver = guest_before_a_signed_in_answer(directory.path());
        resolver.set_private(true);
        resolver.set_private(false);
        assert!(resolver.take_guest_metadata().is_none());
        // The guest stream fails: the page is to be looked up again.
        assert!(!resolver.fall_back_from_guest(ACCOUNT_PAGE));
        assert!(resolver.poll().is_none());
    }

    #[test]
    fn a_signed_in_answer_that_is_to_open_is_looked_up_again_in_a_private_session() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-ready");
        let mut resolver = guest_before_a_signed_in_answer(directory.path());
        assert!(resolver.fall_back_from_guest(ACCOUNT_PAGE));
        resolver.set_private(true);
        let done = wait_for(|| resolver.poll());
        assert!(!done.signed_in);
        assert_eq!((done.request_id, done.resume_from), (7, Some(31.0)));
        assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Public"));
        let calls = fs::read_to_string(directory.path().join("calls")).unwrap();
        assert_eq!(calls.matches("signed").count(), 1, "{calls}");
        assert!(calls.ends_with("signed\npublic\n"), "{calls}");
    }

    #[test]
    fn a_failure_after_a_short_private_session_says_that_the_sign_in_was_left_out() {
        for account in [false, true] {
            let directory = okp_test_fixtures::unique_temp_dir("okp-private-card");
            let exe = directory.path().join("yt-dlp");
            let mut resolver = connected_resolver(&exe);
            hangs_with_cookies(directory.path(), REFUSES);
            resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
            resolver.resolve_guest_ephemeral = Some(Arc::new(|_, _, _| None));
            if account {
                let generation = ask_account(&mut resolver, &exe, 7);
                answer_account(&mut resolver, generation);
            } else {
                resolver.configure_access(false, false);
                resolver.config.managed_executable = Some(exe.clone());
                resolver.set_settings_recovery(true);
                let firefox = ExternalCookies::Browser("firefox".to_owned());
                resolver.set_external_cookies(Some(firefox));
                resolver.start(exe, ACCOUNT_PAGE.to_owned(), Some(31.0), 7);
            }
            signed_run(directory.path());
            resolver.set_private(true);
            resolver.set_private(false);
            let done = wait_for(|| resolver.poll());
            let Err(UrlResolveError::BotWall { sign_in, .. }) = done.outcome else {
                panic!("{:?}", done.outcome);
            };
            assert_eq!(sign_in, SignInOffer::LeftOut, "account: {account}");
            assert_eq!(resolver.sign_in_left_out(), !account);
        }
    }

    #[test]
    fn a_web_view_sign_in_is_not_asked_for_after_a_private_session_during_the_lookup() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-web-view");
        let exe = hangs_with_cookies(directory.path(), REFUSES);
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.set_cookie_dir(directory.path().join("cookies"));
        resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
        resolver.start(exe, ACCOUNT_PAGE.to_owned(), None, 7);
        resolver.set_private(true);
        resolver.set_private(false);
        let mut asked = Vec::new();
        let done = wait_for(|| {
            let done = resolver.poll();
            for event in resolver.take_access_events() {
                if let YoutubeAccessEvent::MintPoToken { video_id } = &event {
                    let video_id = video_id.clone();
                    let answer = YoutubeAccessAction::PoTokenUnavailable { video_id };
                    resolver.access_action(&answer).unwrap();
                }
                asked.push(event);
            }
            done
        });
        assert!(matches!(done.outcome, Err(UrlResolveError::BotWall { .. })));
        assert!(
            !asked
                .iter()
                .any(|event| matches!(event, YoutubeAccessEvent::ExportCookies {})),
            "{asked:?}"
        );
    }

    #[test]
    fn a_private_session_stops_a_background_lookup_with_cookies() {
        for queue in [false, true] {
            let directory = okp_test_fixtures::unique_temp_dir("okp-private-prefetch");
            let exe = hangs_with_cookies(directory.path(), REFUSES);
            let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
            resolver
                .configure(
                    UrlResolverMode::Executable,
                    Some(exe.to_string_lossy().into_owned()),
                    None,
                )
                .unwrap();
            resolver.set_cookie_dir(directory.path().join("cookies"));
            resolver.set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
            if queue {
                resolver.prefetch_queue(Some(ACCOUNT_PAGE));
            } else {
                resolver.prefetch(Some(ACCOUNT_PAGE));
            }
            let pid = signed_run(directory.path());
            resolver.set_private(true);
            resolver.set_private(false);
            wait_until_gone(pid);
            assert!(resolver.prefetch.is_none() && resolver.queue_prefetch.is_none());
        }
    }

    #[test]
    fn connected_account_timeout_and_invalid_material_do_not_start_any_extractor() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-invalid");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        let generation = ask_account(&mut resolver, &exe, 9);
        resolver.pending.as_mut().unwrap().deadline = Instant::now();
        assert!(matches!(
            resolver.poll().unwrap().outcome,
            Err(UrlResolveError::TimedOut)
        ));
        answer_account(&mut resolver, generation);
        for (domain, expires) in [(".notyoutube.com", None), (".youtube.com", Some(1))] {
            let generation = ask_account(&mut resolver, &exe, 10);
            resolver
                .access_action(&YoutubeAccessAction::AccountCookies {
                    generation,
                    cookies: vec![WebCookie {
                        name: "SAPISID".to_owned(),
                        value: "fixture".to_owned(),
                        domain: domain.to_owned(),
                        path: "/".to_owned(),
                        secure: true,
                        http_only: true,
                        expires,
                    }],
                })
                .unwrap();
            assert!(resolver.poll().unwrap().outcome.is_err());
        }
        assert!(!directory.path().join("calls").exists());
    }

    #[test]
    fn connected_account_is_only_for_the_managed_tool_and_https_video_hosts() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-hosts");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        for host in [
            "www.youtube.com",
            "youtube.com",
            "m.youtube.com",
            "music.youtube.com",
        ] {
            assert!(resolver.account_open(&format!("https://{host}/watch?v=fixture0001")));
        }
        for page in [
            "https://www.youtube.com.evil.test/watch?v=fixture0001",
            "https://user@youtube.com/watch?v=fixture0001",
            "https://www.youtube-nocookie.com/embed/fixture0001",
            "https://www.youtube.com:8443/watch?v=fixture0001",
            "https://www.youtube.com/playlist?list=abcdef",
            "http://youtu.be/fixture0001",
        ] {
            assert!(!resolver.account_open(page));
        }
        // Simulate discovery without a managed installation. No account
        // data may reach an extractor found on PATH, even at a bot wall.
        resolver.config.managed_executable = None;
        resolver.start(exe.clone(), ACCOUNT_PAGE.to_owned(), None, 10);
        assert!(wait_for(|| resolver.poll()).outcome.is_ok());
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "guest\n"
        );
        fs::write(directory.path().join("refuse"), "").unwrap();
        resolver.start(exe, "https://youtu.be/fixture0002".to_owned(), None, 11);
        wait_for(|| {
            resolver.poll();
            (!resolver.access_events.is_empty()).then_some(())
        });
        assert!(matches!(
            resolver.take_access_events().as_slice(),
            [YoutubeAccessEvent::MintPoToken { .. }]
        ));
        resolver
            .access_action(&YoutubeAccessAction::PoTokenUnavailable {
                video_id: "fixture0002".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for(|| resolver.poll()).outcome,
            Err(UrlResolveError::BotWall {
                sign_in: SignInOffer::Unavailable,
                ..
            })
        ));
        assert!(resolver.take_access_events().is_empty());
        assert!(
            fs::read_to_string(directory.path().join("calls"))
                .unwrap()
                .lines()
                .all(|line| line == "guest")
        );
    }

    #[test]
    fn connected_account_accepts_a_managed_legacy_macos_copy() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-connected-legacy");
        let exe = directory.path().join("yt-dlp");
        let mut resolver = connected_resolver(&exe);
        let tool = ManagedTool::in_dir(
            directory.path().to_owned(),
            ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
        );
        resolver.config.managed_executable = Some(tool.executable_path());
        resolver.managed = vec![tool];
        assert_ne!(resolver.managed_executable(), Some(exe.as_path()));
        assert_eq!(resolver.discover(), Some(exe.clone()));
        let generation = ask_account(&mut resolver, &exe, 7);
        answer_account(&mut resolver, generation);
        assert!(wait_for(|| resolver.poll()).outcome.is_ok());
        assert_eq!(
            fs::read_to_string(directory.path().join("calls")).unwrap(),
            "signed\n"
        );
    }

    #[test]
    fn connected_account_retry_requires_the_same_live_connection() {
        for change in [
            "empty",
            "private",
            "reconnect",
            "missing-tool",
            "sign-out-before-refusal",
        ] {
            let directory = okp_test_fixtures::unique_temp_dir("okp-connected-retry");
            let exe = directory.path().join("yt-dlp");
            let mut resolver = connected_resolver(&exe);
            let generation = ask_account(&mut resolver, &exe, 7);
            answer_account(&mut resolver, generation);
            assert!(wait_for(|| resolver.poll()).outcome.is_ok());
            if change == "sign-out-before-refusal" {
                resolver
                    .access_action(&YoutubeAccessAction::Account { connected: false })
                    .unwrap();
                assert!(!resolver.retry_after_engine_refusal(ACCOUNT_PAGE));
                continue;
            }
            assert!(resolver.retry_after_engine_refusal(ACCOUNT_PAGE));
            match change {
                "private" => {
                    resolver.set_private(true);
                    resolver.set_private(false);
                }
                "reconnect" => {
                    for connected in [false, true] {
                        resolver
                            .access_action(&YoutubeAccessAction::Account { connected })
                            .unwrap();
                    }
                }
                "missing-tool" => resolver.config.managed_executable = None,
                _ => {}
            }
            assert!(resolver.signed_retry(ACCOUNT_PAGE));
            if change == "empty" {
                let generation = ask_account(&mut resolver, &exe, 8);
                resolver
                    .access_action(&YoutubeAccessAction::AccountCookies {
                        generation,
                        cookies: Vec::new(),
                    })
                    .unwrap();
            } else {
                resolver.start(exe, ACCOUNT_PAGE.to_owned(), Some(31.0), 8);
            }
            assert!(wait_for(|| resolver.poll()).outcome.is_err());
            assert!(resolver.take_access_events().is_empty());
            assert_eq!(
                fs::read_to_string(directory.path().join("calls")).unwrap(),
                "signed\n"
            );
        }
    }

    /// Review of #1253: when the first managed install fails or its wait runs
    /// out, the missing tool is logged once, like any other failed lookup.
    #[test]
    fn a_failed_managed_install_logs_the_missing_tool_once() {
        LOGGED_FAILURES.with(|logged| logged.borrow_mut().clear());
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.mode = UrlResolverMode::Missing;
        resolver.awaiting_tools = Some(AwaitingTools {
            original_url: "https://www.youtube.com/watch?v=fixture0001".to_owned(),
            resume_from: None,
            request_id: 41,
            // The install is over (or the wait expired) and no yt-dlp came.
            deadline: Instant::now(),
        });
        let completion = resolver.poll().expect("the wait is over");
        assert_eq!(completion.request_id, 41);
        assert!(matches!(
            completion.outcome,
            Err(UrlResolveError::ToolMissing)
        ));
        assert!(resolver.poll().is_none());
        let logged = LOGGED_FAILURES.with(|logged| logged.borrow().clone());
        assert_eq!(
            logged,
            vec![format!(
                "Open URL: {}",
                UrlResolveError::ToolMissing.log_line()
            )]
        );
    }

    #[test]
    fn only_the_current_managed_directory_release_starts_with_deno() {
        let root = okp_test_fixtures::unique_temp_dir("okp-managed-processor");
        let mac = ToolSpec::yt_dlp_for("macos", "aarch64").unwrap();
        let tool = ManagedTool::new(root.path(), mac);
        let executable = tool.executable_path();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        resolver.managed.push(tool);
        assert!(resolver.managed_directory_extractor(&executable));
        assert!(!resolver.managed_directory_extractor(&root.path().join("tools/yt-dlp/yt-dlp")));
        assert!(!resolver.managed_directory_extractor(Path::new("/usr/bin/yt-dlp")));
        resolver
            .configure(
                UrlResolverMode::Executable,
                Some(executable.to_string_lossy().into_owned()),
                None,
            )
            .unwrap();
        assert!(!resolver.managed_directory_extractor(&executable));
    }

    #[test]
    fn only_a_loaded_hd_recovery_changes_the_next_public_open() {
        let root = okp_test_fixtures::unique_temp_dir("okp-public-recovery");
        let tool = ManagedTool::new(
            root.path(),
            ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
        );
        let runtime = ManagedTool::new(root.path(), ToolSpec::deno().unwrap());
        let executable = tool.executable_path();
        let script = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *"player_client=android_vr,web_embedded,ios_producer"*)
    echo recovery >> calls
    printf '{"title":"Loaded","duration":12,"height":1080,"url":"http://127.0.0.1:9/item.mp4"}' ;;
  *"player_client=tv_samsung,tv"*)
    for url; do :; done
    until [ -e "refused-${url##*fixture}" ]; do sleep 0.01; done
    echo primary >> calls
    printf 'ERROR: [youtube] x: Requested format is not available.\n' >&2
    exit 1 ;;
  *) exit 2 ;;
esac
"#;
        for (path, body) in [
            (&executable, script),
            (&runtime.executable_path(), "#!/bin/sh\nexit 1\n"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            okp_test_fixtures::write_executable(path, body);
        }
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        resolver.managed = vec![tool, runtime];
        // The guest lookup runs beside the extractor, and its refusal decides which
        // clients the second attempt asks. The first attempt fails only after it.
        let refusals = executable.parent().unwrap().to_owned();
        resolver.resolve_guest = Some(Arc::new(move |url, _, refused| {
            refused.store(true, Ordering::Release);
            let id = url.rsplit("fixture").next().unwrap();
            fs::write(refusals.join(format!("refused-{id}")), "").unwrap();
            None
        }));
        let open = |resolver: &mut SessionUrlResolver, id: u64| {
            let url = format!("https://youtu.be/fixture{id:04}");
            resolver.start(executable.clone(), url, None, id);
            let result = wait_for(|| resolver.poll());
            assert_eq!(result.outcome.unwrap().video_height, Some(1080));
            let path = executable.with_file_name("calls");
            let calls = fs::read_to_string(&path).unwrap();
            fs::write(path, "").unwrap();
            calls
        };
        let both = "primary\nrecovery\n";
        assert_eq!(open(&mut resolver, 1), both);
        resolver.cancel();
        resolver.current_file_loaded();
        assert_eq!(
            open(&mut resolver, 2),
            both,
            "a superseded probe must not count"
        );
        resolver.current_file_loaded();
        assert_eq!(
            open(&mut resolver, 3),
            "recovery\n",
            "repeated the failed first attempt"
        );
        resolver.current_file_loaded();
        resolver.set_private(true);
        resolver.set_private(false);
        assert_eq!(open(&mut resolver, 4), both);
        resolver.current_file_loaded();
        resolver.recovered_at = Some(Instant::now() - RECOVERY_HINT_AGE);
        assert_eq!(open(&mut resolver, 5), both);
    }

    #[test]
    fn only_public_managed_opens_can_use_paired_clients_and_a_persistent_cache() {
        let root = okp_test_fixtures::unique_temp_dir("okp-client-policy");
        let tool = ManagedTool::new(
            root.path(),
            ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
        );
        let exe = tool.executable_path();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed.push(tool);
        resolver.set_cache_dir(Some(root.path().to_owned()));
        let public = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(public.prefer_direct_vod);
        assert!(public.capture_public_vod_probe && public.stream_check.is_none());
        assert_eq!(public.cache_dir, Some(root.path().join("yt-dlp")));
        let prefetch_like = resolver.worker_material(
            &exe,
            AccessMaterial {
                stream_check: Some(youtube_access::probe_public_vod_for_open),
                ..Default::default()
            },
        );
        assert!(!prefetch_like.capture_public_vod_probe && prefetch_like.stream_check.is_some());
        let po_tok = resolver.worker_material(
            &exe,
            AccessMaterial {
                po_token: Some(youtube_access::PoToken {
                    video_id: "fixture0001".into(),
                    visitor_data: None,
                    content_token: "tok".into(),
                    session_token: None,
                }),
                ..Default::default()
            },
        );
        assert!(
            !po_tok.prefer_direct_vod
                && !po_tok.capture_public_vod_probe
                && po_tok.stream_check.is_some()
                && po_tok.no_cache
        );
        let signed = resolver.worker_material(
            &exe,
            AccessMaterial {
                cookies: Some(Vec::new()),
                ..Default::default()
            },
        );
        assert!(
            !signed.prefer_direct_vod
                && !signed.capture_public_vod_probe
                && signed.stream_check.is_some()
                && signed.no_cache
                && signed.cache_dir.is_none()
        );
        resolver.set_private(true);
        let private = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(
            !private.prefer_direct_vod
                && !private.capture_public_vod_probe
                && private.stream_check.is_some()
                && private.no_cache
                && private.cache_dir.is_none()
        );
        resolver.set_private(false);
        let other = resolver.worker_material(Path::new("yt-dlp"), AccessMaterial::default());
        assert!(
            !other.prefer_direct_vod
                && !other.capture_public_vod_probe
                && !other.no_cache
                && other.cache_dir.is_none()
        );
        resolver.mpv_options.push((
            "ytdl-format".into(),
            url_resolver::DEFAULT_YTDL_FORMAT.into(),
        ));
        let custom_fmt = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(!custom_fmt.prefer_direct_vod && !custom_fmt.capture_public_vod_probe);
    }

    #[test]
    fn guest_can_open_first_and_full_result_supplies_metadata_and_fallback() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-race");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800","chapters":[{"start_time":0,"title":"Opening"}]}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 206);
        let guest_url = stream.media_url.clone();
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));
        resolver.start(executable.clone(), url.to_owned(), Some(2.0), 17);
        assert!(matches!(
            resolver.take_open_updates().as_slice(),
            [UrlOpenUpdate::Step(step)] if step.progress.step == UrlOpenStep::GettingDirect {}
                && step.progress.request_id == 17
        ));
        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.request_id, 17);
        assert_eq!(guest.resume_from, Some(2.0));
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));
        assert!(!resolver.is_resolving(), "guest playback can progress");

        wait_for(|| resolver.check_inbox.lock().unwrap().is_some().then_some(()));
        assert!(resolver.take_refused().is_none());
        assert_eq!(resolver.cached_streams(), 1);
        fs::write(directory.path().join("proceed"), "").unwrap();
        let metadata = wait_for(|| {
            assert!(
                resolver.poll().is_none(),
                "metadata must not reopen playback"
            );
            resolver.take_guest_metadata()
        });
        assert_eq!(metadata.chapters[0].title.as_deref(), Some("Opening"));

        let format = resolver.select_format_for(url);
        let warm = resolver.streams.get(url, &format, unix_now()).unwrap();
        assert_eq!(
            warm.media_url, guest_url,
            "keep the playing track and its warm bytes"
        );
        assert_eq!(warm.title.as_deref(), Some("Full"));
        assert_eq!(warm.chapters, metadata.chapters);

        assert!(resolver.retry_after_engine_failure(url));
        resolver.start(executable, url.to_owned(), Some(4.0), 18);
        let fallback = wait_for(|| resolver.poll());
        assert_eq!(fallback.resume_from, Some(4.0));
        assert_eq!(fallback.outcome.unwrap().title.as_deref(), Some("Full"));
        let calls = fs::read_to_string(directory.path().join("invocations")).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "reuse the parallel extractor result"
        );
    }

    #[test]
    fn queue_and_dialog_prefetches_keep_separate_slots() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-queue-prefetch-slots");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let dialog = "https://www.youtube.com/watch?v=fixture0001";
        let queued = "https://www.youtube.com/watch?v=fixture0002";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());

        resolver.prefetch(Some(dialog));
        resolver.prefetch_queue(Some(queued));
        assert_eq!(resolver.dialog_prefetch_url(), Some(dialog));
        assert_eq!(resolver.queue_prefetch_url(), Some(queued));

        // Re-syncing the queue (every playback tick) keeps the dialog's resolve.
        for _ in 0..5 {
            resolver.prefetch_queue(Some(queued));
        }
        resolver.prefetch_queue(None);
        assert_eq!(resolver.dialog_prefetch_url(), Some(dialog));
        assert_eq!(resolver.queue_prefetch_url(), None);

        // The dialog closing or retyping leaves the queue's resolve alone.
        resolver.prefetch_queue(Some(queued));
        resolver.prefetch(None);
        assert_eq!(resolver.queue_prefetch_url(), Some(queued));

        // The shell's cancel before loading the next source keeps it too.
        resolver.prefetch(Some(dialog));
        resolver.cancel();
        assert_eq!(resolver.dialog_prefetch_url(), None);
        assert_eq!(resolver.queue_prefetch_url(), Some(queued));

        // The cancel before opening the dialog's own page keeps its resolve for
        // the start to adopt (#1340); one before any other open ends it.
        resolver.prefetch(Some(dialog));
        resolver.cancel_for_open(dialog);
        assert_eq!(resolver.dialog_prefetch_url(), Some(dialog));
        resolver.cancel_for_open(queued);
        assert_eq!(resolver.dialog_prefetch_url(), None);
        assert_eq!(resolver.queue_prefetch_url(), Some(queued));

        // Next opens the queued track before its prefetch is through: the open
        // drops it and resolves the track itself.
        resolver.start(executable, queued.to_owned(), None, 5);
        assert_eq!(resolver.queue_prefetch_url(), None, "the open ends it");
        fs::write(directory.path().join("proceed"), "").unwrap();
        let done = wait_for(|| resolver.poll());
        assert_eq!(done.request_id, 5);
        assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Full"));
    }

    /// Linux Beta gate of aa48ea33: the queue's prefetch ran its own `yt-dlp`
    /// and Deno while the current track's open was still resolving, and on the
    /// three-core Ubuntu VM every later track took too long to start.
    #[test]
    fn queue_prefetch_waits_until_the_current_open_settles() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-queue-prefetch-settled");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
for url do :; done
printf '%s\n' "$url" >> calls
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let calls = || fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
        let current = "https://www.youtube.com/watch?v=fixture0001";
        let queued = "https://www.youtube.com/watch?v=fixture0002";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        let stream = guest_fixture(current, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));
        resolver.start(executable, current.to_owned(), None, 7);

        // The open's own extractor runs: the queue waits.
        resolver.prefetch_queue(Some(queued));
        assert_eq!(resolver.queue_prefetch_url(), None);

        // The guest stream wins and plays while the extractor goes on for the
        // metadata. The open no longer counts as resolving, yet it is not done.
        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));
        assert!(!resolver.is_resolving());
        assert!(!resolver.open_settled());
        for _ in 0..5 {
            resolver.prefetch_queue(Some(queued));
        }
        assert_eq!(resolver.queue_prefetch_url(), None);
        assert!(
            !calls().contains(queued),
            "no second yt-dlp beside the open"
        );

        // Once the extractor is through, the next track is prefetched.
        fs::write(directory.path().join("proceed"), "").unwrap();
        wait_for(|| {
            let _ = resolver.poll();
            resolver.open_settled().then_some(())
        });
        resolver.prefetch_queue(Some(queued));
        assert_eq!(resolver.queue_prefetch_url(), Some(queued));
        wait_for(|| calls().contains(queued).then_some(()));
    }

    /// #1345: Next adopts a queue prefetch that is still resolving its
    /// track instead of discarding it and starting a competing cold run.
    #[test]
    fn an_open_adopts_an_unfinished_queue_prefetch() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-queue-prefetch-unfinished");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
if [ ! -f first ]; then
  : > first
  while [ ! -f proceed ]; do sleep 0.02; done
fi
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let calls = || fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
        let second = "https://www.youtube.com/watch?v=fixture0002";
        let third = "https://www.youtube.com/watch?v=fixture0003";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());

        // The prefetch of the next track is still running; Next adopts it.
        resolver.prefetch_queue(Some(second));
        wait_for(|| calls().contains("fixture0002").then_some(()));
        assert!(!resolver.queue_prefetch_ready());
        resolver.start(executable.clone(), second.to_owned(), None, 8);
        assert_eq!(resolver.queue_prefetch_url(), None, "the open adopts it");
        fs::write(directory.path().join("proceed"), "").unwrap();
        let opened = wait_for(|| resolver.poll());
        assert_eq!(opened.request_id, 8);
        assert_eq!(opened.outcome.unwrap().title.as_deref(), Some("Full"));
        assert_eq!(
            calls().lines().count(),
            1,
            "the open reused the in-flight prefetch instead of a second run"
        );

        // A prefetch that has resolved is adopted without another run.
        resolver.prefetch_queue(Some(third));
        wait_for(|| resolver.queue_prefetch_ready().then_some(()));
        resolver.start(executable, third.to_owned(), None, 9);
        let adopted = wait_for(|| resolver.poll());
        assert_eq!(adopted.request_id, 9);
        assert_eq!(adopted.outcome.unwrap().title.as_deref(), Some("Full"));
        assert_eq!(calls().lines().count(), 2, "the open adopted the prefetch");
    }

    #[test]
    fn an_open_that_adopts_a_prefetch_still_races_the_guest_stream() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-race-prefetch");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        let stream = guest_fixture(url, 206);
        let (sent, started) = mpsc::channel();
        resolver.resolve_guest = Some(Arc::new(move |url, _, _| {
            sent.send(url.to_owned()).unwrap();
            Some(stream.clone())
        }));

        // The open dialog starts both lookups, but cannot start playback.
        resolver.prefetch(Some(url));
        assert!(
            resolver.prefetch.is_some(),
            "the dialog's URL is prefetched"
        );
        assert_eq!(
            started.recv_timeout(WAIT_LIMIT).as_deref(),
            Ok(url),
            "dialog did not start the guest lookup"
        );
        assert!(resolver.poll().is_none());
        assert!(resolver.take_open_updates().is_empty());
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(resolver.cached_streams(), 0);
        let accepted = "https://youtu.be/fixture0001";
        resolver.start(executable, accepted.to_owned(), Some(24.0), 21);
        assert!(resolver.prefetch.is_none(), "the open adopts the prefetch");

        // The extractor is still blocked, so only the guest stream can open.
        let opened = wait_for(|| resolver.poll());
        assert_eq!(opened.request_id, 21);
        assert_eq!(opened.resume_from, Some(24.0));
        let resolved = opened.outcome.unwrap();
        assert_eq!(resolved.original_url, accepted);
        assert_eq!(resolved.title.as_deref(), Some("Guest"));
        assert!(
            started.try_recv().is_err(),
            "Open repeated the guest lookup"
        );
        fs::write(directory.path().join("proceed"), "").unwrap();
        let full = wait_for(|| {
            assert!(resolver.poll().is_none(), "metadata reopened playback");
            resolver.take_guest_metadata()
        });
        assert_eq!(full.original_url, accepted);
        assert_eq!(full.title.as_deref(), Some("Full"));
    }

    #[test]
    fn a_failed_dialog_extractor_does_not_discard_a_ready_guest_stream() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-early-error");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            "#!/bin/sh\necho 'ERROR: network unavailable' >&2\nexit 1\n",
        );
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let stream = guest_fixture(url, 206);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| {
            (count.fetch_add(1, Ordering::SeqCst) == 0).then(|| stream.clone())
        }));
        resolver.prefetch(Some(url));
        wait_for(|| {
            assert!(resolver.poll().is_none());
            let pending = resolver.prefetch.as_ref().expect("lost the dialog lookup");
            matches!(pending.buffered.last(), Some(PrefetchUpdate::Finished(outcome)) if outcome.result.is_err())
                .then_some(())
        });
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(resolver.cached_streams(), 0);
        resolver.start(executable, url.to_owned(), Some(11.0), 23);
        let opened = wait_for(|| resolver.poll());
        assert_eq!(opened.outcome.unwrap().title.as_deref(), Some("Guest"));
        assert_eq!(opened.resume_from, Some(11.0));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn replacing_or_dismissing_a_dialog_drops_the_early_guest_lookup() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-dialog-guest");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&executable, "#!/bin/sh\nexec sleep 8\n");
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable);
        let (sent, started) = mpsc::channel();
        resolver.resolve_guest = Some(Arc::new(move |url, _, _| {
            sent.send(url.to_owned()).unwrap();
            None
        }));
        let first = "https://www.youtube.com/watch?v=fixture0001";
        let next = "https://www.youtube.com/watch?v=fixture0002";
        for invalid in [
            "file://youtube.com/watch?v=fixture0001",
            "https://user@youtube.com/watch?v=fixture0001",
            "https://youtube.com:bad/watch?v=fixture0001",
            "https://youtu.be/fixture0001?bad query",
        ] {
            resolver.prefetch(Some(invalid));
            assert!(resolver.prefetch.is_none(), "prefetched invalid input");
        }
        resolver.prefetch(Some(first));
        let one = Arc::clone(&resolver.prefetch.as_ref().unwrap().control);
        assert_eq!(started.recv_timeout(WAIT_LIMIT).as_deref(), Ok(first));
        resolver.prefetch(Some("https://youtu.be/fixture0001?t=22"));
        assert!(!one.is_cancelled());
        resolver.prefetch(Some(next));
        assert!(one.is_cancelled());
        assert_eq!(started.recv_timeout(WAIT_LIMIT).as_deref(), Ok(next));
        let two = Arc::clone(&resolver.prefetch.as_ref().unwrap().control);
        resolver.prefetch(None);
        assert!(two.is_cancelled());
        resolver.set_private(true);
        resolver.prefetch(Some(first));
        assert!(resolver.prefetch.is_none());
        resolver.set_private(false);
        resolver
            .mpv_options
            .push(("ytdl-format".into(), "bestaudio".into()));
        resolver.prefetch(Some(first));
        assert!(resolver.prefetch.as_ref().unwrap().guest.is_none());
        resolver.cancel_prefetch();
        assert!(started.try_recv().is_err());
        assert!(resolver.poll().is_none());
        assert!(resolver.take_open_updates().is_empty());
        assert!(resolver.take_access_events().is_empty());
        assert_eq!(resolver.cached_streams(), 0);
    }

    #[test]
    fn a_guest_stream_the_engine_cannot_open_falls_back_to_the_racing_extractor() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-fallback");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));
        resolver.start(executable.clone(), url.to_owned(), Some(3.0), 31);
        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));

        wait_for(|| resolver.check_inbox.lock().unwrap().is_some().then_some(()));
        assert!(resolver.take_refused().is_none());
        assert_eq!(resolver.cached_streams(), 1);

        // The engine fails the guest stream while the extractor still runs:
        // the open waits for that extractor rather than starting another.
        assert!(resolver.fall_back_from_guest(url));
        assert_eq!(
            resolver.cached_streams(),
            0,
            "do not retry failed guest bytes"
        );
        assert!(resolver.is_resolving());
        fs::write(directory.path().join("proceed"), "").unwrap();
        let fallback = wait_for(|| resolver.poll());
        assert_eq!(fallback.request_id, 31);
        assert_eq!(fallback.resume_from, Some(3.0));
        assert_eq!(fallback.outcome.unwrap().title.as_deref(), Some("Full"));
        let calls = fs::read_to_string(directory.path().join("invocations")).unwrap();
        assert_eq!(calls.lines().count(), 1, "the racing extractor is reused");
        assert!(
            !resolver.fall_back_from_guest(url),
            "only a guest stream falls back"
        );
    }

    #[test]
    fn refused_guest_stream_adopts_in_flight_racing_extractor_without_restarting() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-carried-race");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 503);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));
        resolver.start(executable.clone(), url.to_owned(), Some(2.0), 41);

        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));

        // Guest audio probe returns 503 while the racing extractor is still blocked.
        let refused_url = wait_for(|| resolver.take_refused_for_queue(false));
        assert_eq!(refused_url, url);
        // Reopening adopts the in-flight extractor instead of spawning a second one.
        // A seek can complete before the guest check returns a refusal.
        resolver.start(executable, url.to_owned(), Some(163.0), 42);
        assert!(resolver.is_resolving());
        fs::write(directory.path().join("proceed"), "").unwrap();

        let completion = wait_for(|| resolver.poll());
        assert_eq!(completion.request_id, 42);
        assert_eq!(completion.resume_from, Some(163.0));
        assert_eq!(completion.outcome.unwrap().title.as_deref(), Some("Full"));
        let calls = fs::read_to_string(directory.path().join("invocations")).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "racing extractor must be adopted rather than restarted"
        );
    }

    #[test]
    fn carried_extractor_progress_keeps_the_replacement_cancel_id() {
        // The shell can drain a progress event before or after the session
        // polls the worker's completion. Both must name the replacement open.
        for poll_first in [false, true] {
            let directory = okp_test_fixtures::unique_temp_dir("okp-carried-progress");
            let executable = directory.path().join("yt-dlp");
            okp_test_fixtures::write_executable(
                &executable,
                r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  *"player_client="*)
    printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}' ;;
  *)
    while [ ! -f proceed ]; do sleep 0.02; done
    echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot. Use --cookies' >&2
    exit 1 ;;
esac
"#,
            );
            let url = "https://www.youtube.com/watch?v=fixture0001";
            let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
            let stream = guest_fixture(url, 503);
            resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));
            resolver.start(executable.clone(), url.to_owned(), None, 41);
            let guest = wait_for(|| resolver.poll());
            assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));
            assert_eq!(wait_for(|| resolver.take_refused_for_queue(false)), url);
            assert!(matches!(
                resolver.take_open_updates().as_slice(),
                [UrlOpenUpdate::Step(step)] if step.progress.request_id == 41
            ));

            resolver.start(executable, url.to_owned(), Some(13.0), 42);
            // Only now can the original worker report AlternativeClients.
            fs::write(directory.path().join("proceed"), "").unwrap();
            wait_for(|| resolver.inbox.lock().unwrap().is_some().then_some(()));
            let early = poll_first.then(|| resolver.poll().unwrap());
            let updates = resolver.take_open_updates();
            let completion = early.unwrap_or_else(|| resolver.poll().unwrap());
            assert_eq!(completion.request_id, 42);
            assert_eq!(completion.resume_from, Some(13.0));
            assert_eq!(completion.outcome.unwrap().title.as_deref(), Some("Full"));
            let steps: Vec<_> = updates
                .into_iter()
                .filter_map(|update| match update {
                    UrlOpenUpdate::Step(step) => {
                        Some((step.progress.request_id, step.progress.step))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                steps,
                [
                    (
                        42,
                        UrlOpenStep::Resolve {
                            access: AccessStep::Default
                        }
                    ),
                    (
                        42,
                        UrlOpenStep::Resolve {
                            access: AccessStep::AlternativeClients
                        }
                    ),
                ]
            );
        }
    }

    #[test]
    fn a_guest_queue_cannot_publish_an_inflight_public_prefetch() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-prefetch");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&executable, "#!/bin/sh\nexit 1\n");
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable);
        resolver.prefetch(Some("https://www.youtube.com/watch?v=fixture0001"));
        assert!(resolver.prefetch.is_some());
        assert!(resolver.poll_for_queue(true).is_none());
        assert!(resolver.prefetch.is_none());
        assert_eq!(resolver.cached_streams(), 0);
    }

    #[test]
    fn a_completed_prefetch_continues_at_verification_without_repeating_public_attempts() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-prefetch-verification");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot. Use --cookies' >&2
exit 1
"#,
        );
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        resolver.web_view = true;
        resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
        resolver.prefetch(Some("https://www.youtube.com/watch?v=fixture0001"));

        // Deliver the whole worker mailbox before the next session poll.
        let prefetch = resolver.prefetch.as_mut().unwrap();
        let (send, result) = mpsc::channel();
        for update in &prefetch.result {
            send.send(update).unwrap();
        }
        drop(send);
        prefetch.result = result;
        let calls = || fs::read_to_string(directory.path().join("invocations")).unwrap();
        let public = calls();
        assert!(!public.is_empty());
        for _ in 0..2 {
            assert!(resolver.poll().is_none());
            assert!(resolver.take_access_events().is_empty());
            assert!(!resolver.is_resolving());
        }
        resolver.start(
            executable,
            "https://youtu.be/fixture0001?t=42".to_owned(),
            Some(42.0),
            7,
        );
        let event = wait_for(|| {
            assert!(resolver.poll().is_none());
            resolver.take_access_events().into_iter().next()
        });
        assert_eq!(
            event,
            YoutubeAccessEvent::MintPoToken {
                video_id: "fixture0001".to_owned()
            }
        );
        assert_eq!(calls(), public, "Open ran yt-dlp again");
        assert!(resolver.prefetch.is_none());
    }

    #[test]
    fn completed_prefetch_warms_stream_cache() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-prefetch-warm");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
printf '{"title":"Prefetched","duration":50,"url":"http://127.0.0.1:9/pre.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        resolver.prefetch(Some(url));
        assert!(resolver.prefetch.is_some());

        let deadline = Instant::now() + WAIT_LIMIT;
        while resolver.cached_streams() == 0 {
            resolver.poll_prefetch();
            assert!(
                Instant::now() < deadline,
                "prefetch did not warm stream cache"
            );
            thread::sleep(Duration::from_millis(10));
        }

        // Opening via another URL shape hits the warmed cache immediately with 0 extra calls.
        resolver.start(
            executable,
            "https://youtu.be/fixture0001".to_owned(),
            None,
            7,
        );
        let completion = resolver
            .poll()
            .expect("cache hit must resolve synchronously");
        assert_eq!(
            completion.outcome.unwrap().title.as_deref(),
            Some("Prefetched")
        );
        let calls = fs::read_to_string(directory.path().join("invocations")).unwrap();
        assert_eq!(calls.lines().count(), 1);
    }

    #[test]
    fn expiring_the_po_token_budget_publishes_the_next_recovery_step() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.web_view = true;
        let directory = okp_test_fixtures::unique_temp_dir("okp-po-fallback");
        let executable = directory.path().join("yt-dlp");
        fs::write(&executable, "").unwrap();
        resolver.config.managed_executable = Some(executable.clone());
        let job = Job {
            executable,
            original_url: "https://youtu.be/fixture0001".to_owned(),
            resume_from: None,
            request_id: 19,
            format: "best".to_owned(),
            video_id: Some("fixture0001".to_owned()),
            max_attempts: 4,
            tried: vec![AccessStep::Default, AccessStep::AlternativeClients],
            asked_po_token: true,
            asked_cookies: false,
            refusal_retry: false,
            file_signed_fallback: false,
            bot_wall_detail: None,
        };
        resolver.pending = Some(Pending {
            generation: resolver.generation,
            job,
            awaiting: Awaiting::PoToken,
            deadline: Instant::now(),
        });
        assert!(resolver.poll().is_none());
        assert_eq!(
            resolver.take_access_events(),
            [YoutubeAccessEvent::ExportCookies {}]
        );
        assert!(matches!(
            resolver.take_open_updates().as_slice(),
            [UrlOpenUpdate::Step(step)]
                if step.progress.step == UrlOpenStep::VerificationTimedOut {}
                    && step.progress.request_id == 19
                    && step.progress.attempt == Some(3)
        ));
    }

    #[test]
    fn extractor_failure_waits_for_the_guest_and_a_refused_guest_stream_reopens() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-race-extractor-error");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            "#!/bin/sh\necho 'ERROR: extractor failed' >&2\nexit 1\n",
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        for (status, refused) in [(206, false), (503, true)] {
            let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
            let stream = guest_fixture(url, status);
            let confirmed_extractor_failure = Arc::new(AtomicBool::new(false));
            let release = Arc::clone(&confirmed_extractor_failure);
            resolver.resolve_guest = Some(Arc::new(move |_, control, _| {
                while !release.load(Ordering::Acquire) && !control.is_cancelled() {
                    thread::sleep(Duration::from_millis(10));
                }
                Some(stream.clone())
            }));
            resolver.start(executable.clone(), url.to_owned(), None, 1);
            wait_for(|| resolver.inbox.lock().unwrap().is_some().then_some(()));
            assert!(
                resolver.poll().is_none(),
                "the guest lane is still in flight"
            );
            assert!(resolver.is_resolving());
            confirmed_extractor_failure.store(true, Ordering::Release);

            // The guest stream plays at once; its check runs alongside.
            let result = wait_for(|| resolver.poll()).outcome;
            assert_eq!(result.unwrap().title.as_deref(), Some("Guest"));
            wait_for(|| resolver.check_inbox.lock().unwrap().is_some().then_some(()));
            assert_eq!(
                resolver.take_refused().as_deref(),
                refused.then_some(url),
                "audio status {status}"
            );
            if !refused {
                assert_eq!(resolver.cached_streams(), 1);
                assert!(resolver.retry_after_engine_failure(url));
                assert_eq!(
                    resolver.cached_streams(),
                    0,
                    "failed guest must not reopen from cache"
                );
            }
        }
    }

    #[test]
    fn refusal_retry_recovers_via_ephemeral_guest_when_extractor_hits_bot_wall() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-refusal-botwall-guest");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> invocations
case "$*" in
  *--extractor-args*|*--js-runtimes*)
    echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2
    exit 1
    ;;
esac
printf '{"title":"Initial","duration":50,"url":"http://127.0.0.1:9/initial.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let guest_stream = guest_fixture(url, 206);
        let ephemeral_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ephemeral_seen = Arc::clone(&ephemeral_calls);
        // Initial open: cached guest returns None so yt-dlp Default wins.
        resolver.resolve_guest = Some(Arc::new(|_, _, _| None));
        resolver.resolve_guest_ephemeral = Some(Arc::new(move |_, _, _| {
            ephemeral_seen.fetch_add(1, Ordering::AcqRel);
            Some(guest_stream.clone())
        }));

        resolver.start(executable.clone(), url.to_owned(), None, 1);
        let initial = wait_for(|| resolver.poll());
        assert_eq!(initial.outcome.unwrap().title.as_deref(), Some("Initial"));
        assert_eq!(ephemeral_calls.load(Ordering::Acquire), 0);

        // Engine refuses the initial stream: retry jumps past Default where
        // JsRuntime/AlternativeClients hit BotWall, and ephemeral guest rescues.
        assert!(resolver.retry_after_engine_refusal(url));
        resolver.start(executable, url.to_owned(), None, 2);
        let recovered = wait_for(|| resolver.poll());
        assert_eq!(
            recovered.outcome.unwrap().title.as_deref(),
            Some("Guest"),
            "refusal retry should recover via ephemeral guest instead of BotWall"
        );
        assert_eq!(ephemeral_calls.load(Ordering::Acquire), 1);
    }

    #[test]
    fn private_session_recovers_via_ephemeral_guest_without_cookies_or_cache() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-ephemeral-guest");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> invocations
echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2
exit 1
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_external_cookies(Some(youtube_access::ExternalCookies::Browser(
            "firefox".to_owned(),
        )));
        resolver.set_private(true);

        let cached_guest_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cached_seen = Arc::clone(&cached_guest_calls);
        let ephemeral_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ephemeral_seen = Arc::clone(&ephemeral_calls);
        let guest_stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| {
            cached_seen.fetch_add(1, Ordering::AcqRel);
            None
        }));
        resolver.resolve_guest_ephemeral = Some(Arc::new(move |_, _, _| {
            ephemeral_seen.fetch_add(1, Ordering::AcqRel);
            Some(guest_stream.clone())
        }));

        resolver.start(executable, url.to_owned(), None, 1);
        let opened = wait_for(|| resolver.poll());
        assert_eq!(opened.outcome.unwrap().title.as_deref(), Some("Guest"));
        assert_eq!(
            cached_guest_calls.load(Ordering::Acquire),
            0,
            "private session must not use the cached-visitor guest lane"
        );
        assert_eq!(ephemeral_calls.load(Ordering::Acquire), 1);
        assert_eq!(
            resolver.cached_streams(),
            0,
            "private session must not write to the stream cache"
        );
        let invocations =
            fs::read_to_string(directory.path().join("invocations")).unwrap_or_default();
        assert!(
            !invocations.contains("--cookies"),
            "private session must never pass cookies: {invocations}"
        );
    }

    #[test]
    fn private_session_never_falls_back_to_shared_guest_when_ephemeral_absent() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-private-no-shared-guest");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2
exit 1
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_private(true);

        let cached_guest_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cached_seen = Arc::clone(&cached_guest_calls);
        let guest_stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| {
            cached_seen.fetch_add(1, Ordering::AcqRel);
            Some(guest_stream.clone())
        }));
        resolver.resolve_guest_ephemeral = None;

        resolver.start(executable, url.to_owned(), None, 1);
        let opened = wait_for(|| resolver.poll());
        assert!(
            matches!(opened.outcome, Err(UrlResolveError::BotWall { .. })),
            "expected BotWall when ephemeral guest is absent in Private Session"
        );
        assert_eq!(
            cached_guest_calls.load(Ordering::Acquire),
            0,
            "private session must never fall back to the shared guest resolver"
        );
    }

    #[test]
    fn take_refused_on_guest_stream_hands_off_to_racing_extractor() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-refused-handoff");
        let executable = directory.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Extractor","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        );
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 403);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| Some(stream.clone())));

        resolver.start(executable, url.to_owned(), None, 1);
        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));

        // Alongside check detects the 403 audio track while extractor is racing.
        wait_for(|| resolver.check_inbox.lock().unwrap().is_some().then_some(()));
        assert_eq!(
            resolver.take_refused(),
            None,
            "refused guest stream hands off to the racing extractor instead of reopening"
        );
        assert!(resolver.is_resolving());

        fs::write(directory.path().join("proceed"), "").unwrap();
        let recovered = wait_for(|| resolver.poll());
        assert_eq!(
            recovered.outcome.unwrap().title.as_deref(),
            Some("Extractor")
        );
        let invocations = fs::read_to_string(directory.path().join("invocations")).unwrap();
        assert_eq!(
            invocations.lines().count(),
            1,
            "did not restart yt-dlp when the racing extractor was already running"
        );
    }

    fn guest_fixture(url: &str, audio_status: u16) -> ResolvedUrlStream {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for request in listener.incoming().take(2) {
                let Ok(mut socket) = request else { break };
                let mut request_line = String::new();
                let _ = BufReader::new(&mut socket).read_line(&mut request_line);
                let status = if request_line.starts_with("GET /audio") {
                    audio_status
                } else {
                    206
                };
                let response = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: 4\r\nConnection: close\r\n\r\nclip"
                );
                let _ = socket.write_all(response.as_bytes());
            }
        });
        ResolvedUrlStream {
            original_url: url.to_owned(),
            media_url: format!("http://127.0.0.1:{port}/video.mp4"),
            audio_url: Some(format!("http://127.0.0.1:{port}/audio.m4a")),
            title: Some("Guest".to_owned()),
            youtube: None,
            web_page: None,
            duration: Some(50.0),
            is_live: false,
            user_agent: None,
            referrer: None,
            chapters: Vec::new(),
            storyboard: None,
            storyboard_timeline: None,
            thumbnail_url: None,
            media_content_length: None,
            audio_content_length: None,
            media_ext: None,
            audio_ext: None,
            video_height: None,
            av1: None,
        }
    }

    fn wait_for<T>(mut result: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            if let Some(result) = result() {
                return result;
            }
            assert!(Instant::now() < deadline, "resolve did not complete");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn worker_material_scopes_js_cache_dir_and_standby_away_from_private_cookies_and_connected_account()
     {
        let root = okp_test_fixtures::unique_temp_dir("okp-worker-js-cache");
        let cache_root = root.path().join("cache");
        let tool = ManagedTool::new(
            root.path(),
            ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
        );
        let exe = tool.executable_path();
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        okp_test_fixtures::write_executable(&exe, "#!/bin/sh\nexit 0\n");

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_cache_dir(Some(cache_root.clone()));
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![tool];

        let public_material = resolver.worker_material(&exe, AccessMaterial::default());
        assert_eq!(
            public_material.js_cache_dir.as_deref(),
            Some(cache_root.join("deno").as_path())
        );
        assert_eq!(
            public_material.cache_dir.as_deref(),
            Some(cache_root.join("yt-dlp").as_path())
        );
        assert!(public_material.standby.is_some());
        assert!(!public_material.no_cache);

        let with_cookies = resolver.worker_material(
            &exe,
            AccessMaterial {
                cookies: Some(vec![youtube_access::WebCookie {
                    name: "SID".to_owned(),
                    value: "secret".to_owned(),
                    domain: ".youtube.com".to_owned(),
                    path: "/".to_owned(),
                    secure: true,
                    http_only: true,
                    expires: None,
                }]),
                ..AccessMaterial::default()
            },
        );
        assert!(with_cookies.js_cache_dir.is_none());
        assert!(with_cookies.cache_dir.is_none());
        assert!(with_cookies.standby.is_none());
        assert!(with_cookies.no_cache);

        let with_po = resolver.worker_material(
            &exe,
            AccessMaterial {
                po_token: Some(youtube_access::PoToken {
                    video_id: "fixture0001".to_owned(),
                    visitor_data: None,
                    content_token: "tok".to_owned(),
                    session_token: None,
                }),
                ..AccessMaterial::default()
            },
        );
        assert!(with_po.js_cache_dir.is_none());
        assert!(with_po.standby.is_none());
        assert!(with_po.no_cache);

        resolver.set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
        let with_external = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(with_external.js_cache_dir.is_none());
        assert!(with_external.cache_dir.is_none());
        assert!(with_external.standby.is_none());
        assert!(with_external.no_cache);
        resolver.set_external_cookies(None);

        assert!(resolver.set_session_po_token(
            Some(SessionPoToken {
                content_token: "Mn0Abc-_=".to_owned(),
                visitor_data: None,
            }),
            Duration::from_secs(60),
        ));
        let with_session_po = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(with_session_po.js_cache_dir.is_none());
        assert!(with_session_po.standby.is_none());
        assert!(resolver.set_session_po_token(None, Duration::ZERO));

        resolver.configure_access(true, false);
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        let tool2 = ManagedTool::new(
            root.path(),
            ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
        );
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![tool2];
        let with_account = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(with_account.js_cache_dir.is_none());
        assert!(with_account.standby.is_none());
        assert!(!with_account.capture_isolated_vod_probe);
        let with_account_cookies = resolver.worker_material(
            &exe,
            AccessMaterial {
                cookies: Some(vec![youtube_access::WebCookie {
                    name: "SID".to_owned(),
                    value: "secret".to_owned(),
                    domain: ".youtube.com".to_owned(),
                    path: "/".to_owned(),
                    secure: true,
                    http_only: true,
                    expires: None,
                }]),
                ..AccessMaterial::default()
            },
        );
        assert!(with_account_cookies.capture_isolated_vod_probe);
        assert!(!with_account_cookies.capture_public_vod_probe);
        assert!(with_account_cookies.js_cache_dir.is_none());
        assert!(with_account_cookies.standby.is_none());
        assert!(with_account_cookies.no_cache);
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: false })
            .unwrap();

        resolver.set_private(true);
        let private_material = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(private_material.js_cache_dir.is_none());
        assert!(private_material.standby.is_none());
        assert!(private_material.no_cache);

        resolver.set_private(false);
        resolver
            .mpv_options
            .push(("ytdl-format".to_owned(), "best".to_owned()));
        let custom_fmt = resolver.worker_material(&exe, AccessMaterial::default());
        assert!(custom_fmt.standby.is_none());
    }

    #[test]
    fn configure_access_prewarms_ready_managed_tools_and_standby_only_when_allowed() {
        let root = okp_test_fixtures::unique_temp_dir("okp-prewarm-ready");
        let data_dir = root.path().join("data");
        let cache_dir = root.path().join("cache");
        let yt_log = root.path().join("yt.log");
        let deno_log = root.path().join("deno.log");
        let batch_log = root.path().join("batch.log");

        let host_yt = ToolSpec::yt_dlp().unwrap();
        let host_yt_is_zip_dir =
            matches!(host_yt.packaging, managed_tools::Packaging::ZipDir { .. });
        let host_deno = ToolSpec::deno().unwrap();
        let yt_tool = ManagedTool::new(&data_dir, host_yt);
        let deno_tool = ManagedTool::new(&data_dir, host_deno);
        let now = unix_now();
        for (spec, tool, body) in [
            (
                host_yt.packaging,
                &yt_tool,
                format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", yt_log.display()),
            ),
            (
                ToolSpec::deno().unwrap().packaging,
                &deno_tool,
                format!(
                    "#!/bin/sh\necho \"DENO_DIR=${{DENO_DIR:-}} $*\" >> '{}'\nexit 0\n",
                    deno_log.display()
                ),
            ),
        ] {
            let exe = tool.executable_path();
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            okp_test_fixtures::write_executable(&exe, body);
            let state_dir = match spec {
                managed_tools::Packaging::ZipDir { .. } => exe.parent().unwrap().parent().unwrap(),
                _ => exe.parent().unwrap(),
            };
            fs::write(
                state_dir.join("state.json"),
                format!("{{\"checked_at\":{now}}}"),
            )
            .unwrap();
        }

        // Disabled by default -> ready tools are not prewarmed.
        let mut disabled = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        disabled.set_data_dir(Some(data_dir.clone()));
        disabled.set_cache_dir(Some(cache_dir.clone()));
        disabled.configure_access(false, true);
        disabled.wait_for_managed_warm();
        assert!(!yt_log.exists());
        assert!(!deno_log.exists());

        // Private session -> never prewarms or touches persistent DENO_DIR.
        let mut priv_res = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        priv_res.set_prewarm_managed_tools(true);
        priv_res.set_private(true);
        priv_res.set_data_dir(Some(data_dir.clone()));
        priv_res.set_cache_dir(Some(cache_dir.clone()));
        priv_res.configure_access(false, true);
        priv_res.wait_for_managed_warm();
        assert!(!yt_log.exists());
        assert!(!deno_log.exists());

        // Public + prewarm enabled -> warms ready tools even when !check_due.
        let mut enabled = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        enabled.set_prewarm_managed_tools(true);
        enabled.set_data_dir(Some(data_dir.clone()));
        enabled.set_cache_dir(Some(cache_dir.clone()));
        enabled.configure_access(false, true);
        enabled.wait_for_managed_warm();
        let deno_ran = fs::read_to_string(&deno_log).unwrap_or_default();
        if host_yt_is_zip_dir {
            assert!(enabled.standby.lock().unwrap().is_some());
            let yt_ran = wait_for(|| {
                let text = fs::read_to_string(&yt_log).unwrap_or_default();
                (!text.is_empty()).then_some(text)
            });
            assert!(yt_ran.contains("--batch-file -"), "{yt_ran}");
            enabled.clear_standby();
        } else {
            let yt_ran = fs::read_to_string(&yt_log).unwrap_or_default();
            assert!(yt_ran.contains("--version"), "{yt_ran}");
        }
        assert!(deno_ran.contains("--cached-only"), "{deno_ran}");
        assert!(
            deno_ran.contains(&format!("DENO_DIR={}", cache_dir.join("deno").display())),
            "{deno_ran}"
        );

        // Managed ZipDir replenishes standby, serves an open without respawning,
        // and drops standby on set_private(true).
        let mac_yt = ManagedTool::new(&data_dir, ToolSpec::yt_dlp_for("macos", "aarch64").unwrap());
        let mac_exe = mac_yt.executable_path();
        fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
        let batch_script = format!(
            r#"#!/bin/sh
echo "SPAWN $*" >> '{log}'
while IFS= read -r line; do
  printf '{{"title":"Standby","duration":15,"height":1080,"url":"http://127.0.0.1:9/v.mp4"}}\n'
  exit 0
done
"#,
            log = batch_log.display()
        );
        okp_test_fixtures::write_executable(&mac_exe, batch_script);
        enabled.config.managed_executable = Some(mac_exe.clone());
        enabled.managed = vec![mac_yt, deno_tool];
        enabled.maybe_replenish_standby();
        enabled.wait_for_managed_warm();
        assert!(enabled.standby.lock().unwrap().is_some());

        enabled.start(
            mac_exe,
            "https://www.youtube.com/watch?v=fixture9999".to_owned(),
            None,
            1,
        );
        let completed = wait_for(|| enabled.poll());
        assert_eq!(completed.outcome.unwrap().title.as_deref(), Some("Standby"));
        let spawns = fs::read_to_string(&batch_log).unwrap();
        assert_eq!(
            spawns.lines().count(),
            1,
            "standby worker must handle open without spawning a second process: {spawns}"
        );
        assert!(spawns.contains("--batch-file -"), "{spawns}");

        enabled.current_file_loaded();
        enabled.wait_for_managed_warm();
        assert!(enabled.standby.lock().unwrap().is_some());
        enabled.set_private(true);
        assert!(enabled.standby.lock().unwrap().is_none());
    }

    #[test]
    fn connected_account_clears_standby_and_never_routes_through_standby_or_guest() {
        let root = okp_test_fixtures::unique_temp_dir("okp-account-no-standby");
        let data_dir = root.path().join("data");
        let cache_dir = root.path().join("cache");
        let calls_log = root.path().join("calls.log");

        let yt_tool =
            ManagedTool::new(&data_dir, ToolSpec::yt_dlp_for("macos", "aarch64").unwrap());
        let deno_tool = ManagedTool::new(&data_dir, ToolSpec::deno().unwrap());
        let exe = yt_tool.executable_path();
        let deno_exe = deno_tool.executable_path();
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::create_dir_all(deno_exe.parent().unwrap()).unwrap();
        okp_test_fixtures::write_executable(&deno_exe, "#!/bin/sh\nexit 0\n");
        okp_test_fixtures::write_executable(
            &exe,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$*" in
  *"--batch-file -"*)
    sleep 30
    exit 0
    ;;
  *"--no-cache-dir"*"--cookies"*)
    printf '{{"title":"Account OK","duration":40,"url":"http://127.0.0.1:9/acct.mp4"}}\n'
    ;;
  *)
    printf '{{"title":"Unexpected Non-Account","duration":40,"url":"http://127.0.0.1:9/bad.mp4"}}\n'
    ;;
esac
"#,
                log = calls_log.display()
            ),
        );

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_prewarm_managed_tools(true);
        resolver.set_data_dir(Some(data_dir));
        resolver.set_cache_dir(Some(cache_dir.clone()));
        resolver.set_cookie_dir(root.path().join("cookies"));
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        let guest_called = Arc::new(AtomicBool::new(false));
        let guest_flag = Arc::clone(&guest_called);
        resolver.resolve_guest = Some(Arc::new(move |_, _, _| {
            guest_flag.store(true, Ordering::Release);
            None
        }));

        // Populate public standby while disconnected.
        resolver.maybe_replenish_standby();
        resolver.wait_for_managed_warm();
        assert!(resolver.standby.lock().unwrap().is_some());

        // Connecting account must tear down standby immediately and keep it empty.
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        assert!(resolver.standby.lock().unwrap().is_none());
        resolver.maybe_replenish_standby();
        resolver.wait_for_managed_warm();
        assert!(resolver.standby.lock().unwrap().is_none());

        let generation = ask_account(&mut resolver, &exe, 77);
        answer_account(&mut resolver, generation);
        let done = wait_for(|| resolver.poll());
        assert!(done.signed_in);
        assert_eq!(done.outcome.unwrap().title.as_deref(), Some("Account OK"));
        assert!(!guest_called.load(Ordering::Acquire));

        resolver.current_file_loaded();
        resolver.wait_for_managed_warm();
        assert!(resolver.standby.lock().unwrap().is_none());

        let logged = fs::read_to_string(&calls_log).unwrap();
        let non_standby: Vec<_> = logged
            .lines()
            .filter(|line| !line.contains("--batch-file -"))
            .collect();
        assert_eq!(non_standby.len(), 1, "{logged}");
        assert!(non_standby[0].contains("--no-cache-dir"), "{logged}");
        assert!(!non_standby[0].contains("--cache-dir"), "{logged}");
        assert!(!cache_dir.join("yt-dlp").exists());
        assert!(!cache_dir.join("deno").exists());
    }

    #[test]
    fn cancelling_standby_open_aborts_immediately_without_leaking_process() {
        let root = okp_test_fixtures::unique_temp_dir("okp-standby-cancel");
        let data_dir = root.path().join("data");
        let cache_dir = root.path().join("cache");
        let pid_file = root.path().join("standby.pid");
        let state_file = root.path().join("standby.state");

        let yt_tool =
            ManagedTool::new(&data_dir, ToolSpec::yt_dlp_for("macos", "aarch64").unwrap());
        let deno_tool = ManagedTool::new(&data_dir, ToolSpec::deno().unwrap());
        let exe = yt_tool.executable_path();
        let deno_exe = deno_tool.executable_path();
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::create_dir_all(deno_exe.parent().unwrap()).unwrap();
        okp_test_fixtures::write_executable(&deno_exe, "#!/bin/sh\nexit 0\n");
        okp_test_fixtures::write_executable(
            &exe,
            format!(
                r#"#!/bin/sh
echo $$ > '{pid}'
IFS= read -r _url || exit 1
echo sleeping > '{state}'
sleep 30
"#,
                pid = pid_file.display(),
                state = state_file.display(),
            ),
        );

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_prewarm_managed_tools(true);
        resolver.set_data_dir(Some(data_dir));
        resolver.set_cache_dir(Some(cache_dir));
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        resolver.maybe_replenish_standby();
        resolver.wait_for_managed_warm();
        assert!(resolver.standby.lock().unwrap().is_some());

        resolver.start(
            exe,
            "https://www.youtube.com/watch?v=fixture9999".to_owned(),
            None,
            88,
        );
        wait_for(|| {
            fs::read_to_string(&state_file)
                .ok()
                .filter(|s| s.contains("sleeping"))
        });
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let started = Instant::now();
        resolver.cancel();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // SAFETY: kill(pid, 0) checks whether the cancelled standby child exited.
            if unsafe { libc::kill(pid, 0) != 0 } {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cancelled standby process {pid} survived > 2s"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(resolver.poll().is_none());
    }

    #[test]
    fn connected_account_warms_managed_binaries_without_spawning_standby_or_shared_deno_cache() {
        let root = okp_test_fixtures::unique_temp_dir("okp-account-bin-warm");
        let data_dir = root.path().join("data");
        let cache_dir = root.path().join("cache");
        let yt_log = root.path().join("yt.log");
        let deno_log = root.path().join("deno.log");

        let host_yt = ToolSpec::yt_dlp().unwrap();
        let host_deno = ToolSpec::deno().unwrap();
        let yt_tool = ManagedTool::new(&data_dir, host_yt);
        let deno_tool = ManagedTool::new(&data_dir, host_deno);
        let now = unix_now();
        for (spec, tool, body) in [
            (
                host_yt.packaging,
                &yt_tool,
                format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", yt_log.display()),
            ),
            (
                host_deno.packaging,
                &deno_tool,
                format!(
                    "#!/bin/sh\necho \"DENO_DIR=${{DENO_DIR:-}} $*\" >> '{}'\nexit 0\n",
                    deno_log.display()
                ),
            ),
        ] {
            let exe = tool.executable_path();
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            okp_test_fixtures::write_executable(&exe, body);
            let state_dir = match spec {
                managed_tools::Packaging::ZipDir { .. } => exe.parent().unwrap().parent().unwrap(),
                _ => exe.parent().unwrap(),
            };
            fs::write(
                state_dir.join("state.json"),
                format!("{{\"checked_at\":{now}}}"),
            )
            .unwrap();
        }

        // Case 1: Account connected before configure_access -> no standby, no shared DENO_DIR,
        // and no contending `--version` warmups for already-installed tools.
        let mut connected_first = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        connected_first.set_prewarm_managed_tools(true);
        connected_first.set_data_dir(Some(data_dir.clone()));
        connected_first.set_cache_dir(Some(cache_dir.clone()));
        connected_first.configure_access(true, false);
        connected_first
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        connected_first.configure_access(true, true);
        connected_first.wait_for_managed_warm();

        assert!(connected_first.standby.lock().unwrap().is_none());
        assert!(
            !yt_log.exists(),
            "must not spawn contending --version or standby when account is connected"
        );
        assert!(
            !deno_log.exists(),
            "must not warm deno when account is connected"
        );
        assert!(!cache_dir.join("deno").exists());

        // Case 2: Configure first, then Account { connected: true } arrives -> no surviving standby.
        let mut configure_first = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        configure_first.set_prewarm_managed_tools(true);
        configure_first.set_data_dir(Some(data_dir));
        configure_first.set_cache_dir(Some(cache_dir.clone()));
        configure_first.configure_access(true, true);
        configure_first
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        configure_first.wait_for_managed_warm();
        assert!(configure_first.standby.lock().unwrap().is_none());
        let final_deno_log = fs::read_to_string(&deno_log).unwrap_or_default();
        let _ = cache_dir;
        assert!(
            !final_deno_log.contains("--version"),
            "connected-account open must not contend with --version warmups: {final_deno_log}"
        );
    }

    fn setup_managed_ejs_fixture(
        root: &Path,
        lib_js: &str,
        core_js: &str,
        worker_log: Option<&Path>,
        deno_calls_log: Option<&Path>,
        fail_deno: bool,
    ) -> (ManagedTool, ManagedTool, PathBuf, PathBuf) {
        let data_dir = root.join("data");
        let yt_tool =
            ManagedTool::new(&data_dir, ToolSpec::yt_dlp_for("macos", "aarch64").unwrap());
        let deno_tool = ManagedTool::new(&data_dir, ToolSpec::deno().unwrap());
        let yt_exe = yt_tool.executable_path();
        let deno_exe = deno_tool.executable_path();
        let solver_dir = yt_exe
            .parent()
            .unwrap()
            .join("_internal/yt_dlp_ejs/yt/solver");
        fs::create_dir_all(&solver_dir).unwrap();
        fs::create_dir_all(deno_exe.parent().unwrap()).unwrap();
        fs::write(solver_dir.join("lib.min.js"), lib_js).unwrap();
        fs::write(solver_dir.join("core.min.js"), core_js).unwrap();
        okp_test_fixtures::write_executable(
            &yt_exe,
            "#!/bin/sh\nprintf '{\"title\":\"EJS\",\"duration\":15,\"height\":1080,\"url\":\"http://127.0.0.1:9/v.mp4\"}\\n'\n",
        );

        let worker_py = root.join("fake-worker.py");
        let wlog_str = worker_log
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let worker_py_body = format!(
            r#"import json, re, sys, time
txt = open(sys.argv[1], encoding="utf-8").read()
nonce = re.search(r'const NONCE = "([^"]+)"', txt).group(1)
wlog = {wlog:?}
def log(msg):
    if wlog:
        with open(wlog, "a", encoding="utf-8") as fh:
            fh.write(msg + "\n")
def send(rid, obj):
    print(f"OKP_EJS_FRAME:{{nonce}}:{{rid}}:" + json.dumps(obj), flush=True)
send(0, {{"ok": True, "ready": True}})
log("READY")
for ln in sys.stdin:
    ln = ln.strip()
    if not ln:
        continue
    m = json.loads(ln)
    rid = m.get("id", 0)
    player = m.get("player", "")
    if player == "HANG_FOREVER":
        log("GOT_HANG")
        time.sleep(60)
        continue
    log("SOLVE:" + player)
    res = {{
        "type": "result",
        "responses": [
            {{"type": "result", "data": {{c: "PRE:" + c for c in req.get("challenges", [])}}}}
            for req in m.get("requests", [])
        ],
        "preprocessed_player": "PRE:" + player,
    }}
    send(rid, {{"ok": True, "result": res}})
"#,
            wlog = wlog_str
        );
        fs::write(&worker_py, worker_py_body).unwrap();

        let dlog_str = deno_calls_log
            .map(|p| format!("printf '%s\\n' \"$*\" >> '{}'\n", p.display()))
            .unwrap_or_default();
        let run_action = if fail_deno {
            "exit 1".to_owned()
        } else {
            format!(
                r#"if [ "$1" = "run" ]; then
  for a in "$@"; do last="$a"; done
  if [ -f "$last" ] && grep -q "_okpWorkerMain" "$last"; then
    exec python3 '{}' "$last"
  fi
fi
IN_LEN=$(wc -c | tr -d '[:space:]')
printf '{{"fallback":true,"stdin_len":%s}}\n' "$IN_LEN""#,
                worker_py.display()
            )
        };
        okp_test_fixtures::write_executable(
            &deno_exe,
            format!(
                "#!/bin/sh\n{dlog}if [ \"$1\" = \"--version\" ]; then\n  echo \"deno 2.0.0-test\"\n  exit 0\nfi\n{run_action}\n",
                dlog = dlog_str,
                run_action = run_action
            ),
        );

        let now = unix_now();
        for (spec, tool) in [
            (ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(), &yt_tool),
            (ToolSpec::deno().unwrap(), &deno_tool),
        ] {
            let exe = tool.executable_path();
            let state_dir = match spec.packaging {
                managed_tools::Packaging::ZipDir { .. } => exe.parent().unwrap().parent().unwrap(),
                _ => exe.parent().unwrap(),
            };
            fs::write(
                state_dir.join("state.json"),
                format!("{{\"checked_at\":{now}}}"),
            )
            .unwrap();
        }
        (yt_tool, deno_tool, yt_exe, deno_exe)
    }

    fn env_val<'a>(env: &'a [(String, std::ffi::OsString)], key: &str) -> Option<&'a str> {
        env.iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.to_str())
    }

    #[test]
    fn ejs_broker_f4_update_and_standby_compatibility_and_f9_priority() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ejs-sess-f4");
        let cache_dir = root.path().join("cache");
        let lib_v1 = "const lib = { helper: (x) => x };\n";
        let core_v1 = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root.path(), lib_v1, core_v1, None, None, false);

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_prewarm_managed_tools(true);
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.set_cache_dir(Some(cache_dir));
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];

        let fg = resolver.worker_material(&exe, AccessMaterial::default());
        assert_eq!(env_val(&fg.extra_env, "OKP_EJS_PRIORITY"), Some("fg"));
        assert_eq!(env_val(&fg.extra_env, "OKP_EJS_CACHE_WRITE"), Some("1"));
        assert!(env_val(&fg.extra_env, "OKP_EJS_VER_FILE").is_some());
        let sock1 = env_val(&fg.extra_env, "OKP_EJS_SOCK").unwrap().to_owned();
        let shim1 = resolver
            .public_ejs_broker
            .as_ref()
            .unwrap()
            .broker
            .shim_path()
            .to_path_buf();
        assert_eq!(fg.js_runtime, youtube_access::js_runtime_args(&shim1));

        // StandbyKey must match foreground worker_material identically and never shift dynamically.
        let standby_key = resolver.current_standby_key().unwrap();
        let expected_key = youtube_access::public_vod_standby_key(
            &exe,
            url_resolver::DEFAULT_YTDL_FORMAT,
            fg.cache_dir.as_deref(),
            fg.js_cache_dir.as_deref(),
            &fg.js_runtime,
            &fg.extra_env,
            false,
        );
        assert_eq!(standby_key, expected_key);

        // Background queue prefetch uses bg priority and never consumes foreground standby.
        let bg = resolver.worker_material_with_priority(&exe, AccessMaterial::default(), false);
        assert_eq!(env_val(&bg.extra_env, "OKP_EJS_PRIORITY"), Some("bg"));
        assert!(bg.standby.is_none());

        // F4: in-place lib.min.js solver update restarts public broker on a new socket.
        let solver_lib = exe
            .parent()
            .unwrap()
            .join("_internal/yt_dlp_ejs/yt/solver/lib.min.js");
        fs::write(solver_lib, "const lib = { helper: (x) => 'v2:' + x };\n").unwrap();
        let fg2 = resolver.worker_material(&exe, AccessMaterial::default());
        let sock2 = env_val(&fg2.extra_env, "OKP_EJS_SOCK").unwrap();
        assert_ne!(sock1, sock2);
    }

    #[test]
    fn ejs_broker_f5_account_vs_public_isolation_and_exclusions() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ejs-sess-f5");
        let cache_dir = root.path().join("cache");
        let lib_js = "const lib = { helper: (x) => x };\n";
        let core_js = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root.path(), lib_js, core_js, None, None, false);

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.set_cache_dir(Some(cache_dir));
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];

        let pub_mat = resolver.worker_material(&exe, AccessMaterial::default());
        let pub_sock = env_val(&pub_mat.extra_env, "OKP_EJS_SOCK")
            .unwrap()
            .to_owned();
        assert!(resolver.public_ejs_broker.is_some());
        assert!(resolver.account_ejs_broker.is_none());

        // Exclusions while public: ad-hoc cookies, per-video PO token, external cookies,
        // session PO token, custom ytdl-format, non-managed exe, and Private mode.
        let cookie_mat = AccessMaterial {
            cookies: Some(vec![youtube_access::WebCookie {
                name: "SID".to_owned(),
                value: "secret".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: true,
                expires: None,
            }]),
            ..AccessMaterial::default()
        };
        assert!(
            resolver
                .worker_material(&exe, cookie_mat.clone())
                .extra_env
                .is_empty()
        );
        let po_mat = AccessMaterial {
            po_token: Some(youtube_access::PoToken {
                video_id: "fixture0001".to_owned(),
                visitor_data: None,
                content_token: "tok".to_owned(),
                session_token: None,
            }),
            ..AccessMaterial::default()
        };
        assert!(resolver.worker_material(&exe, po_mat).extra_env.is_empty());

        resolver.set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
        assert!(resolver.public_ejs_broker.is_none());
        assert!(
            resolver
                .worker_material(&exe, AccessMaterial::default())
                .extra_env
                .is_empty()
        );
        resolver.set_external_cookies(None);

        assert!(resolver.set_session_po_token(
            Some(SessionPoToken {
                content_token: "Mn0Abc-_=".to_owned(),
                visitor_data: None,
            }),
            Duration::from_secs(60),
        ));
        assert!(
            resolver
                .worker_material(&exe, AccessMaterial::default())
                .extra_env
                .is_empty()
        );
        assert!(resolver.set_session_po_token(None, Duration::ZERO));

        assert!(
            resolver
                .worker_material(Path::new("yt-dlp"), AccessMaterial::default())
                .extra_env
                .is_empty()
        );

        // Connected account uses an isolated broker with separate socket & dedicated
        // `<cache>/yt-ejs-account` disk cache (strictly separate from public `yt-ejs`).
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        assert!(resolver.public_ejs_broker.is_none());
        let acct_mat = resolver.worker_material(&exe, cookie_mat.clone());
        let acct_sock = env_val(&acct_mat.extra_env, "OKP_EJS_SOCK")
            .unwrap()
            .to_owned();
        assert_ne!(pub_sock, acct_sock);
        assert_eq!(
            env_val(&acct_mat.extra_env, "OKP_EJS_CACHE_WRITE"),
            Some("1")
        );
        assert!(resolver.account_ejs_broker.is_some());
        let acct_cache = resolver
            .account_ejs_broker
            .as_ref()
            .unwrap()
            .key
            .cache_dir
            .clone()
            .expect("connected account has dedicated isolated cache dir");
        assert_eq!(acct_cache, root.path().join("cache").join("yt-ejs-account"));
        fs::create_dir_all(&acct_cache).unwrap();
        let acct_entry = acct_cache.join("signed-entry.js");
        fs::write(&acct_entry, "cached").unwrap();

        // Disconnect clears account broker RAM and wipes dedicated account disk cache.
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: false })
            .unwrap();
        assert!(resolver.account_ejs_broker.is_none());
        assert!(
            !acct_entry.exists(),
            "disconnect must wipe account EJS cache"
        );

        // Reconnect, repopulate account cache, and switch to Private -> wipes account cache too.
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        let _ = resolver.worker_material(&exe, cookie_mat.clone());
        assert!(resolver.account_ejs_broker.is_some());
        fs::create_dir_all(&acct_cache).unwrap();
        fs::write(&acct_entry, "cached2").unwrap();
        resolver.set_private(true);
        assert!(resolver.account_ejs_broker.is_none());
        assert!(resolver.public_ejs_broker.is_none());
        assert!(
            !acct_entry.exists(),
            "set_private(true) must wipe account EJS cache"
        );
        assert!(
            resolver
                .worker_material(&exe, cookie_mat)
                .extra_env
                .is_empty()
        );

        resolver.set_private(false);
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: false })
            .unwrap();
        resolver
            .mpv_options
            .push(("ytdl-format".to_owned(), "best".to_owned()));
        assert!(
            resolver
                .worker_material(&exe, AccessMaterial::default())
                .extra_env
                .is_empty()
        );
    }

    #[test]
    fn ejs_broker_f3_negative_cache_skips_respawn() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ejs-sess-f3");
        let calls_log = root.path().join("deno-calls.log");
        let lib_js = "const lib = { helper: (x) => x };\n";
        let core_js = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root.path(), lib_js, core_js, None, Some(&calls_log), true);

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];

        let first = resolver.resolve_ejs_broker(&exe, false).unwrap();
        let deadline = Instant::now() + WAIT_LIMIT;
        while !first.is_failed() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(first.is_failed(), "broker should fail when deno exits 1");
        drop(first);

        // Next lookup observes failure, stores 5-min cooldown, and clears slot.
        assert!(resolver.resolve_ejs_broker(&exe, false).is_none());
        let logged_after_fail = fs::read_to_string(&calls_log)
            .unwrap_or_default()
            .lines()
            .count();

        // Subsequent lookup within cooldown must not spawn Deno again.
        assert!(resolver.resolve_ejs_broker(&exe, false).is_none());
        let logged_after_cooldown = fs::read_to_string(&calls_log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(logged_after_fail, logged_after_cooldown);
    }

    #[test]
    fn ejs_broker_f8_f12_launch_and_private_no_network_no_spawn_on_cache_dir() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ejs-sess-f8-f12");
        let calls_log = root.path().join("deno-calls.log");
        let cache_dir = root.path().join("cache");
        let lib_js = "const lib = { helper: (x) => x };\n";
        let core_js = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root.path(), lib_js, core_js, None, Some(&calls_log), false);

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_prewarm_managed_tools(true);
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        resolver.set_cache_dir(Some(cache_dir.clone()));
        assert!(resolver.public_ejs_broker.is_none());
        assert!(resolver.account_ejs_broker.is_none());
        assert!(!calls_log.exists(), "set_cache_dir must never spawn broker");

        // Restored Private session never spawns broker or deno on prewarm/replenish.
        resolver.set_private(true);
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![
            ManagedTool::new(
                &root.path().join("data"),
                ToolSpec::yt_dlp_for("macos", "aarch64").unwrap(),
            ),
            ManagedTool::new(&root.path().join("data"), ToolSpec::deno().unwrap()),
        ];
        resolver.maybe_replenish_standby();
        resolver.wait_for_managed_warm();
        assert!(resolver.public_ejs_broker.is_none());
        assert!(resolver.account_ejs_broker.is_none());
        assert!(!calls_log.exists(), "Private launch must never spawn deno");

        // First-install warm-up guard suppresses premature EjsBroker spawn until finished.
        resolver.set_private(false);
        resolver.first_install = true;
        resolver.update_running.store(true, Ordering::Release);
        assert!(resolver.resolve_ejs_broker(&exe, false).is_none());
        resolver.update_running.store(false, Ordering::Release);
        resolver.first_install = false;
        let _ = cache_dir;
    }

    #[test]
    fn ejs_broker_f2_set_private_unblocks_hung_solve_fast() {
        let root = okp_test_fixtures::unique_temp_dir("okp-ejs-sess-f2");
        let worker_log = root.path().join("worker.log");
        let lib_js = "const lib = { helper: (x) => x };\n";
        let core_js = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root.path(), lib_js, core_js, Some(&worker_log), None, false);

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.configure_access(false, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];

        let mat = resolver.worker_material(&exe, AccessMaterial::default());
        let shim = resolver
            .public_ejs_broker
            .as_ref()
            .unwrap()
            .broker
            .shim_path()
            .to_path_buf();
        let logged = |text: &str| {
            wait_for(|| {
                let log = fs::read_to_string(&worker_log).unwrap_or_default();
                log.contains(text).then_some(())
            });
        };
        // A request that comes before the worker has started is given up after two seconds and
        // goes to Deno itself. On a loaded machine the start of Python takes longer.
        logged("READY");
        let hang_script = format!(
            "{lib_js}\n{core_js}\nconsole.log(JSON.stringify(jsc.default({{\"type\":\"player\",\"player\":\"HANG_FOREVER\",\"requests\":[{{\"type\":\"n\",\"challenges\":[\"h1\"]}}]}})));\n"
        );
        let shim_env = mat.extra_env.clone();
        let handle = thread::spawn(move || {
            // The shim was just written: another test thread's fork can still hold it open.
            let mut child = okp_core::process_spawn::spawn(
                std::process::Command::new(&shim)
                    .args(["run", "--no-prompt", "-"])
                    .envs(shim_env)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped()),
            )
            .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(hang_script.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        });

        logged("GOT_HANG");

        let drop_start = Instant::now();
        resolver.set_private(true);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "set_private blocked on hung EjsBroker for {:?}",
            drop_start.elapsed()
        );
        let out = handle.join().unwrap();
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "hung solve thread took too long to finish: {:?}",
            out
        );
    }

    #[cfg(unix)]
    fn write_logging_yt_dlp_stub(exe: &Path, log_path: &Path) {
        okp_test_fixtures::write_executable(
            exe,
            format!(
                "#!/bin/sh\nprintf 'RUN:%s\\n' \"$*\" >> '{}'\nprintf '{{\"title\":\"FALLBACK\",\"duration\":60,\"height\":1080,\"url\":\"http://127.0.0.1:9/v.mp4\"}}\\n'\n",
                log_path.display()
            ),
        );
    }

    #[cfg(unix)]
    pub(crate) fn signed_test_cookies() -> Vec<WebCookie> {
        vec![
            WebCookie {
                name: "LOGIN_INFO".to_owned(),
                value: "logged".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: true,
                expires: None,
            },
            WebCookie {
                name: "SAPISID".to_owned(),
                value: "session_sap".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: false,
                expires: None,
            },
        ]
    }

    #[cfg(unix)]
    fn read_loopback_http(stream: &mut std::net::TcpStream) -> (String, String, String) {
        use std::io::{BufRead, BufReader, Read};
        stream.set_read_timeout(Some(WAIT_LIMIT)).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        assert_ne!(reader.read_line(&mut first).unwrap(), 0);
        let mut headers = String::new();
        let mut len = 0usize;
        loop {
            let mut ln = String::new();
            assert_ne!(reader.read_line(&mut ln).unwrap(), 0);
            if ln == "\r\n" || ln == "\n" {
                break;
            }
            if let Some((k, v)) = ln.split_once(':')
                && k.trim().eq_ignore_ascii_case("content-length")
            {
                len = v.trim().parse().unwrap_or(0);
            }
            headers.push_str(&ln);
        }
        let mut body = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut body).unwrap();
        }
        (first, headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[cfg(unix)]
    pub(crate) struct SignedLoopback {
        stop: Arc<AtomicBool>,
        server: Option<thread::JoinHandle<()>>,
        iframe_hits: Arc<std::sync::atomic::AtomicUsize>,
        js_hits: Arc<std::sync::atomic::AtomicUsize>,
        calls_log: PathBuf,
        executable: PathBuf,
    }

    #[cfg(unix)]
    impl Drop for SignedLoopback {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(server) = self.server.take() {
                let result = server.join();
                if !thread::panicking() {
                    result.unwrap();
                }
            }
        }
    }

    #[cfg(unix)]
    #[derive(Clone, Copy)]
    pub(crate) enum SignedNextReply {
        Title(&'static str),
        MissingTitle,
        Error,
    }

    #[cfg(unix)]
    pub(crate) fn signed_loopback(
        resolver: &mut SessionUrlResolver,
        root: &Path,
        late_reply: Option<(Duration, SignedNextReply)>,
        metadata_notify: Notify,
    ) -> SignedLoopback {
        use std::io::{ErrorKind, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        let cache_dir = root.join("cache");
        let calls_log = root.join("ytdlp.calls");
        let lib_js = "const lib = { helper: (x) => x };\n";
        let core_js = "const jsc = { default(i) { return { type: 'result', responses: [] }; } };\n";
        let (yt_tool, deno_tool, exe, _) =
            setup_managed_ejs_fixture(root, lib_js, core_js, None, None, false);
        write_logging_yt_dlp_stub(&exe, &calls_log);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let iframe_hits = Arc::new(AtomicUsize::new(0));
        let js_hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let origin_s = origin.clone();
        let iframe_s = Arc::clone(&iframe_hits);
        let js_s = Arc::clone(&js_hits);
        let stop_s = Arc::clone(&stop);

        let srv = thread::spawn(move || {
            let v_bytes = vec![b'V'; 32 * 1024];
            let a_bytes = vec![b'A'; 16 * 1024];
            while !stop_s.load(Ordering::Acquire) {
                let (mut sock, _) = match listener.accept() {
                    Ok(p) => p,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(_) => break,
                };
                sock.set_nonblocking(false).unwrap();
                let (first, _, req_body) = read_loopback_http(&mut sock);
                let target = first.split_whitespace().nth(1).unwrap_or("");
                if target == "/iframe_api" {
                    iframe_s.fetch_add(1, Ordering::AcqRel);
                    let body = r#"url='https:\/\/www.youtube.com\/s\/player\/ab12cd34\/api.js';"#;
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/s/player/ab12cd34/") {
                    js_s.fetch_add(1, Ordering::AcqRel);
                    let body = "var x={sts:20444};";
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/youtubei/v1/player") {
                    let req: serde_json::Value = serde_json::from_str(&req_body).unwrap();
                    let vid = req["videoId"].as_str().unwrap();
                    let title = late_reply.is_none().then(|| format!("Direct-{vid}"));
                    let body = serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "videoDetails": { "videoId": vid, "title": title, "lengthSeconds": "90" },
                        "streamingData": {
                            "adaptiveFormats": [
                                {
                                    "itag": 299,
                                    "mimeType": "video/mp4; codecs=\"avc1.64002a\"",
                                    "height": 1080,
                                    "fps": 60,
                                    "contentLength": v_bytes.len().to_string(),
                                    "signatureCipher": format!("s=S1&sp=sig&url={origin_s}%2Fvideoplayback%3Fid%3D{vid}%26n%3DNV%26t%3Dv")
                                },
                                {
                                    "itag": 251,
                                    "mimeType": "audio/webm; codecs=\"opus\"",
                                    "bitrate": 160000,
                                    "contentLength": a_bytes.len().to_string(),
                                    "url": format!("{origin_s}/videoplayback?id={vid}&n=NA&t=a")
                                }
                            ]
                        }
                    })
                    .to_string();
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/youtubei/v1/next") {
                    if let Some((delay, reply)) = late_reply {
                        let (status, title) = match reply {
                            SignedNextReply::Title(title) => ("200 OK", Some(title)),
                            SignedNextReply::MissingTitle => ("200 OK", None),
                            SignedNextReply::Error => ("500 Internal Server Error", None),
                        };
                        let body = serde_json::json!({
                            "videoPrimaryInfoRenderer": { "title": { "simpleText": title } },
                            "playerOverlays": {
                                "chapters": [
                                    { "chapterRenderer": { "timeRangeStartMillis": "0", "title": { "simpleText": "Opening" } } },
                                    { "chapterRenderer": { "timeRangeStartMillis": "30000", "title": { "simpleText": "Second chapter" } } }
                                ]
                            }
                        }).to_string();
                        thread::spawn(move || {
                            thread::sleep(delay);
                            let _ = write!(
                                sock,
                                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        });
                    }
                } else if target.starts_with("/videoplayback") {
                    assert!(target.contains("n=PRE%3A") || target.contains("n=PRE:"));
                    let data = if target.contains("t=a") {
                        &a_bytes
                    } else {
                        &v_bytes
                    };
                    let end = 511usize;
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len(),
                        end + 1
                    );
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(&data[..=end]);
                }
            }
        });

        resolver.set_data_dir(Some(root.join("data")));
        resolver.set_cache_dir(Some(cache_dir.clone()));
        resolver.set_direct_signed_player_for_test(Arc::new(
            DirectSignedPlayer::for_loopback_test(origin).with_metadata_notify(metadata_notify),
        ));
        resolver
            .configure(UrlResolverMode::System, None, None)
            .unwrap();
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();

        SignedLoopback {
            stop,
            server: Some(srv),
            iframe_hits,
            js_hits,
            calls_log,
            executable: exe,
        }
    }

    #[cfg(unix)]
    #[test]
    fn direct_signed_session_caches_player_skips_yt_dlp_and_isolates_cache() {
        let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-sess-ok");
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let fixture = signed_loopback(&mut resolver, root.path(), None, Arc::new(|| {}));
        let exe = &fixture.executable;
        let cookies = signed_test_cookies();
        for (req_id, url) in [
            (1u64, "https://www.youtube.com/watch?v=aqz-KE-bpKQ"),
            (2u64, "https://www.youtube.com/watch?v=LXb3EKWsInQ"),
        ] {
            resolver.start_with_account(
                exe.to_owned(),
                url.to_owned(),
                None,
                req_id,
                SignIn::Allowed,
            );
            let evs = resolver.take_access_events();
            let gen_id = match evs.as_slice() {
                [YoutubeAccessEvent::AccountCookies { generation }] => *generation,
                other => panic!("expected AccountCookies event, got {other:?}"),
            };
            resolver
                .access_action(&YoutubeAccessAction::AccountCookies {
                    generation: gen_id,
                    cookies: cookies.clone(),
                })
                .unwrap();
            let comp = wait_for(|| resolver.poll());
            assert!(comp.outcome.is_ok(), "{:?}", comp.outcome);
            assert!(
                comp.probed_tracks
                    .as_ref()
                    .is_some_and(okp_core::youtube_stream::ProbedVodTracks::is_isolated)
            );
        }

        assert_eq!(fixture.iframe_hits.load(Ordering::Acquire), 1);
        assert_eq!(fixture.js_hits.load(Ordering::Acquire), 1);
        assert!(
            !fixture.calls_log.exists(),
            "direct signed open must not invoke yt-dlp"
        );
        let acct_dir = root.path().join("cache/yt-ejs-account");
        assert!(acct_dir.join("signed-player.json").exists());

        // Switching account off wipes signed-player.json and yt-ejs-account.
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: false })
            .unwrap();
        assert!(!acct_dir.join("signed-player.json").exists());

        // Reconnect, repopulate signed-player.json, then switch to Private -> wiped too.
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();
        resolver
            .signed_player_cache
            .store(Some(&acct_dir), "ab12cd34", 20444, unix_now());
        assert!(acct_dir.join("signed-player.json").exists());
        resolver.set_private(true);
        assert!(!acct_dir.join("signed-player.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn direct_signed_login_required_terminates_without_yt_dlp_or_guest_fallback() {
        use std::io::Write;
        use std::net::TcpListener;

        let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-sess-refuse");
        let cache_dir = root.path().join("cache");
        let calls_log = root.path().join("ytdlp.calls");
        let (yt_tool, deno_tool, exe, _) = setup_managed_ejs_fixture(
            root.path(),
            "const lib = 1;",
            "const core = 1;",
            None,
            None,
            false,
        );
        write_logging_yt_dlp_stub(&exe, &calls_log);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let srv = thread::spawn(move || {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().unwrap();
                let (first, _, _) = read_loopback_http(&mut sock);
                let target = first.split_whitespace().nth(1).unwrap_or("");
                if target == "/iframe_api" {
                    let body = r#"url='https:\/\/www.youtube.com\/s\/player\/ab12cd34\/api.js';"#;
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/s/player/ab12cd34/") {
                    let body = "var x={sts:20444};";
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/youtubei/v1/player") {
                    let body = serde_json::json!({
                        "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "Age restricted" }
                    })
                    .to_string();
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });

        let guest_calls = Arc::new(AtomicBool::new(false));
        let gc = Arc::clone(&guest_calls);
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_guest_resolver(Arc::new(move |_, _, _| {
            gc.store(true, Ordering::Release);
            None
        }));
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.set_cache_dir(Some(cache_dir));
        resolver.set_direct_signed_player_for_test(Arc::new(
            DirectSignedPlayer::for_loopback_test(origin),
        ));
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();

        resolver.start_with_account(
            exe,
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ".to_owned(),
            None,
            10,
            SignIn::Allowed,
        );
        let evs = resolver.take_access_events();
        let [YoutubeAccessEvent::AccountCookies { generation }] = evs.as_slice() else {
            panic!("expected AccountCookies");
        };
        resolver
            .access_action(&YoutubeAccessAction::AccountCookies {
                generation: *generation,
                cookies: signed_test_cookies(),
            })
            .unwrap();
        let comp = wait_for(|| resolver.poll());
        srv.join().unwrap();

        assert!(matches!(
            comp.outcome,
            Err(UrlResolveError::BotWall {
                sign_in: SignInOffer::AlreadySignedIn,
                ..
            })
        ));
        assert!(
            !guest_calls.load(Ordering::Acquire),
            "must not fall back to guest"
        );
        assert!(
            !calls_log.exists(),
            "must not invoke yt-dlp on LOGIN_REQUIRED"
        );
    }

    #[cfg(unix)]
    #[test]
    fn direct_signed_unplayable_falls_back_to_yt_dlp_signed_in() {
        use std::io::Write;
        use std::net::TcpListener;

        let root = okp_test_fixtures::unique_temp_dir("okp-direct-signed-sess-fb");
        let cache_dir = root.path().join("cache");
        let calls_log = root.path().join("ytdlp.calls");
        let (yt_tool, deno_tool, exe, _) = setup_managed_ejs_fixture(
            root.path(),
            "const lib = 1;",
            "const core = 1;",
            None,
            None,
            false,
        );
        write_logging_yt_dlp_stub(&exe, &calls_log);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let srv = thread::spawn(move || {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().unwrap();
                let (first, _, _) = read_loopback_http(&mut sock);
                let target = first.split_whitespace().nth(1).unwrap_or("");
                if target == "/iframe_api" {
                    let body = r#"url='https:\/\/www.youtube.com\/s\/player\/ab12cd34\/api.js';"#;
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/s/player/ab12cd34/") {
                    let body = "var x={sts:20444};";
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if target.starts_with("/youtubei/v1/player") {
                    let body = serde_json::json!({
                        "playabilityStatus": { "status": "UNPLAYABLE", "reason": "Try fallback" }
                    })
                    .to_string();
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_data_dir(Some(root.path().join("data")));
        resolver.set_cache_dir(Some(cache_dir));
        resolver.set_direct_signed_player_for_test(Arc::new(
            DirectSignedPlayer::for_loopback_test(origin),
        ));
        resolver.configure_access(true, false);
        resolver.config.managed_executable = Some(exe.clone());
        resolver.managed = vec![yt_tool, deno_tool];
        resolver
            .access_action(&YoutubeAccessAction::Account { connected: true })
            .unwrap();

        resolver.start_with_account(
            exe,
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ".to_owned(),
            None,
            11,
            SignIn::Allowed,
        );
        let evs = resolver.take_access_events();
        let [YoutubeAccessEvent::AccountCookies { generation }] = evs.as_slice() else {
            panic!("expected AccountCookies");
        };
        resolver
            .access_action(&YoutubeAccessAction::AccountCookies {
                generation: *generation,
                cookies: signed_test_cookies(),
            })
            .unwrap();
        let comp = wait_for(|| resolver.poll());
        srv.join().unwrap();

        assert_eq!(comp.outcome.unwrap().title.as_deref(), Some("FALLBACK"));
        let logged = fs::read_to_string(&calls_log).unwrap();
        assert!(logged.contains("--cookies"));
        assert!(logged.contains("player_skip=configs"));
    }
}
