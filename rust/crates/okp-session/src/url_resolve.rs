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
//! [`okp_core::youtube_access`] (#1117). The worker runs the steps that need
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
use okp_mpv::{Mpv, MpvError};

use crate::status::{TimedUrlStep, UrlOpenStep};
use crate::youtube_access::{YoutubeAccessAction, YoutubeAccessEvent};

pub type Notify = Arc<dyn Fn() + Send + Sync>;
/// Custom direct guest resolver callback for tests and shells.
pub type ResolveGuest =
    Arc<dyn Fn(&str, &ResolveControl) -> Option<ResolvedUrlStream> + Send + Sync>;

/// Load the resolved streams and their per-file metadata in libmpv.
pub fn load_resolved_mpv(
    mpv: &Mpv,
    resolved: &ResolvedUrlStream,
    resume_from: Option<f64>,
) -> Result<Option<i64>, MpvError> {
    let mut options = vec![("ytdl", "no".to_owned())];
    if let Some(seconds) = resume_from {
        options.push((
            "start",
            crate::protocol::media_position(seconds).to_string(),
        ));
    }
    for (name, value) in [
        ("force-media-title", &resolved.title),
        ("audio-file", &resolved.audio_url),
        ("user-agent", &resolved.user_agent),
        ("referrer", &resolved.referrer),
    ] {
        if let Some(value) = value {
            options.push((name, value.clone()));
        }
    }
    if let Some(chapters) = resolved.chapters_ffmetadata() {
        options.push(("chapters-file", format!("memory://{chapters}")));
    }
    mpv.set_media_source(None);
    okp_core::open_trace::mark("mpv loadfile");
    mpv.load_with_file_options(&resolved.media_url, &options)
}

/// How long the resolver waits for the shell to answer a request before it
/// goes on without that step.
pub const SHELL_ANSWER_TIMEOUT: Duration = Duration::from_secs(45);
const PO_TOKEN_OPEN_BUDGET: Duration = Duration::from_secs(3);
const PREFETCH_MAX_AGE: Duration = Duration::from_secs(30);
/// A queued track is reached minutes after its resolve started, so the queue's
/// prefetch stays adoptable for longer than the Open URL dialog's.
const QUEUE_PREFETCH_MAX_AGE: Duration = Duration::from_secs(15 * 60);
/// How long an open waits for the player's first own `yt-dlp` and Deno
/// before it goes on with whatever is there.
pub const MANAGED_TOOL_WAIT: Duration = Duration::from_secs(180);

/// Terminal result of one background `yt-dlp` resolution.
pub struct ResolveCompletion {
    pub generation: u64,
    pub original_url: String,
    pub resume_from: Option<f64>,
    pub request_id: u64,
    pub outcome: Result<ResolvedUrlStream, UrlResolveError>,
}

struct ActiveResolution {
    generation: u64,
    control: Arc<ResolveControl>,
}

struct Prefetch {
    url: String,
    format: String,
    executable: PathBuf,
    started: Instant,
    control: Arc<ResolveControl>,
    result: Receiver<PrefetchUpdate>,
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
    /// The first sanitized bot-wall detail seen in this job, kept for logs.
    bot_wall_detail: Option<String>,
}

pub(crate) enum UrlOpenUpdate {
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
    /// The stream came from [`ResolvedStreamCache`]; no `yt-dlp` ran.
    from_cache: bool,
}

struct GuestCandidate {
    finished: Instant,
    job: Job,
    stream: ResolvedUrlStream,
}

struct GuestRace {
    receiver: Receiver<Option<GuestCandidate>>,
    control: Arc<ResolveControl>,
    request_id: u64,
    max_attempts: usize,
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
    /// This open is already a re-resolve: its failure is final.
    refusal_retry: bool,
}

/// How the next start of a page resolves after its stream was given up.
struct RetryHint {
    page: String,
    /// Skip the resolved-stream cache.
    fresh: bool,
    start: AccessStep,
    refusal_retry: bool,
    /// True when the refused stream came from the direct guest player, so the
    /// retry lets the extractor resolve without immediately re-racing guest.
    from_guest: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Awaiting {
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
    /// Ephemeral guest resolver (fresh visitor per call, never reads/writes the
    /// session's cached visitor) for Private Sessions and refusal retries (#1331).
    resolve_guest_ephemeral: Option<ResolveGuest>,
    guest_result: Option<GuestRace>,
    extractor_failure: Option<ResolveCompletion>,
    guest_started: bool,
    guest_metadata: Option<ResolvedUrlStream>,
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
    /// The managed `yt-dlp`, then the managed Deno; empty when off.
    managed: Vec<ManagedTool>,
    release_source: Arc<dyn ReleaseSource + Send + Sync>,
    update_running: Arc<AtomicBool>,
    update_thread: Option<thread::JoinHandle<()>>,
}

impl SessionUrlResolver {
    pub fn new(notify: Notify, mpv_options: Vec<(String, String)>) -> Self {
        Self {
            config: UrlResolverConfig::default(),
            mpv_options,
            generation: 0,
            active: None,
            prefetch: None,
            queue_prefetch: None,
            resolve_guest: None,
            resolve_guest_ephemeral: None,
            guest_result: None,
            extractor_failure: None,
            guest_started: false,
            guest_metadata: None,
            guest_fallback: None,
            inbox: Arc::new(Mutex::new(None)),
            updates: Arc::default(),
            current_step: Arc::default(),
            notify,
            ready: None,
            pending: None,
            awaiting_tools: None,
            access_events: Vec::new(),
            web_view: false,
            settings_recovery: false,
            private: false,
            po_tokens: PoTokenCache::default(),
            session_po_token: None,
            external_cookies: None,
            streams: ResolvedStreamCache::default(),
            served: None,
            check_inbox: Arc::new(Mutex::new(None)),
            retry_hint: None,
            cookie_dir: std::env::temp_dir(),
            data_dir: None,
            managed: Vec::new(),
            release_source: Arc::new(GithubRelease),
            update_running: Arc::new(AtomicBool::new(false)),
            update_thread: None,
        }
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
        Ok(())
    }

    /// Supply the shell's current raw mpv options before starting a resolve.
    pub fn set_mpv_options(&mut self, options: Vec<(String, String)>) {
        self.mpv_options = options;
    }

    /// The data directory the player's own `yt-dlp` copy lives under.
    pub fn set_data_dir(&mut self, data_dir: Option<PathBuf>) {
        self.data_dir = data_dir;
    }

    /// Enable direct guest playback for a session whose engine can apply
    /// extractor metadata after playback has begun.
    pub fn enable_guest_start(&mut self) {
        let guest = Arc::new(GuestPlayer::default());
        let warm = Arc::clone(&guest);
        let _ = thread::Builder::new()
            .name("okp-youtube-guest-warm".to_owned())
            .spawn(move || warm.warm());
        let ephemeral = Arc::clone(&guest);
        self.resolve_guest = Some(Arc::new(move |url, control| guest.resolve(url, control)));
        self.resolve_guest_ephemeral = Some(Arc::new(move |url, control| {
            ephemeral.resolve_ephemeral(url, control)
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

    /// Apply the shell's capabilities (`youtube_access.configure`). Turning the
    /// managed copy on prefers it in discovery and checks for a release when
    /// one is due.
    pub fn configure_access(&mut self, web_view: bool, managed_yt_dlp: bool) {
        self.cancel_prefetch();
        self.cancel_queue_prefetch();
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
        self.check_managed(managed_tools::CHECK_INTERVAL);
    }

    /// Follow the session's privacy: a private session never asks for or uses
    /// the YouTube sign-in.
    pub fn set_private(&mut self, private: bool) {
        self.private = private;
        if private {
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
        }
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
            self.cancel_prefetch();
            self.cancel_queue_prefetch();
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
                    self.cancel_prefetch();
                    self.cancel_queue_prefetch();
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
                self.cancel_prefetch();
                self.cancel_queue_prefetch();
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

    /// Wait for a running managed-copy update to finish (tests).
    pub fn wait_for_managed_update(&mut self) {
        if let Some(handle) = self.update_thread.take() {
            let _ = handle.join();
        }
    }

    /// The managed Deno, once installed: every `yt-dlp` run is pointed at it.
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
        let running = Arc::clone(&self.update_running);
        let source = Arc::clone(&self.release_source);
        let notify = Arc::clone(&self.notify);
        let spawned = thread::Builder::new()
            .name("okp-yt-dlp-update".to_owned())
            .spawn(move || {
                // A failed check leaves the installed copy (or PATH) in use and
                // is tried again on the next schedule.
                for tool in due {
                    let installed = matches!(
                        tool.update(source.as_ref(), now),
                        Ok(managed_tools::UpdateOutcome::Installed { .. })
                    );
                    if installed && let Some(executable) = tool.installed() {
                        managed_tools::warm_up(&executable, Duration::from_secs(120));
                    }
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

    /// True while the managed tools are being installed and at least one of
    /// them is not there yet: the first install on a fresh profile. A later
    /// update replaces a working copy in place and is not waited for.
    #[must_use]
    pub fn installing_managed_tools(&self) -> bool {
        self.update_running.load(Ordering::Acquire)
            && self.managed.iter().any(|tool| tool.installed().is_none())
    }

    /// True when a page URL can be resolved now or once the first managed
    /// install finishes ([`Self::start_when_ready`]).
    #[must_use]
    pub fn resolver_expected(&self) -> bool {
        self.discover().is_some() || self.installing_managed_tools()
    }

    /// Current Open URL presentation state (tooling hint and availability).
    #[must_use]
    pub fn open_url_state(&self) -> OpenUrlStateView {
        if self.discover().is_some() {
            OpenUrlStateView::new(true)
        } else if self.installing_managed_tools() {
            OpenUrlStateView::preparing()
        } else {
            OpenUrlStateView::new(false)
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
            candidate == Some(prefetch.url.as_str())
                && prefetch.started.elapsed() < PREFETCH_MAX_AGE
        }) {
            return;
        }
        self.cancel_prefetch();
        if let Some(url) = candidate {
            self.prefetch = self.spawn_prefetch(url);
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
        self.queue_prefetch = self.spawn_prefetch(url);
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
                && youtube_access::youtube_video_id(url).is_some()
                && !self.resolution_blocks_prefetch(url)
        })
    }

    fn spawn_prefetch(&mut self, url: &str) -> Option<Prefetch> {
        let format = self.select_format_for(url);
        if self.streams.get(url, &format, unix_now()).is_some() {
            return None;
        }
        let executable = self.discover()?;
        let po_token = youtube_access::youtube_video_id(url)
            .as_deref()
            .and_then(|id| self.po_token_for(id));
        let material = self.worker_material(AccessMaterial {
            po_token,
            ..AccessMaterial::default()
        });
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
        worker.ok().map(|_| Prefetch {
            url: url.to_owned(),
            format,
            executable,
            started: Instant::now(),
            control,
            result,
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
        // Both an immediately available extractor and a just-completed
        // managed install enter here. A watch URL with a list stays single.
        if let Some(page) = PlaylistPage::parse(&original_url) {
            self.start_playlist(executable, page, resume_from, request_id);
            return;
        }
        self.cancel_active();
        self.poll_queue_prefetch();
        okp_core::open_trace::begin(&format!("open request {request_id}"));
        let format = self.select_format_for(&original_url);
        let video_id = youtube_access::youtube_video_id(&original_url);
        let po_token = video_id.as_deref().and_then(|id| self.po_token_for(id));
        let can_ask = video_id.is_some() && self.web_view;
        let has_external_cookies = !self.private && self.external_cookies.is_some();
        let max_attempts = if okp_core::youtube_open::is_youtube_url(&original_url) {
            2 + usize::from(self.managed_js_runtime().is_some())
                + usize::from(can_ask || po_token.is_some())
                + usize::from((can_ask && !self.private) || has_external_cookies)
        } else {
            1
        };
        let page = resolved_stream_cache::page_key(&original_url);
        let retry = self.retry_hint.take().filter(|hint| hint.page == page);
        let kept = if self.private || retry.as_ref().is_some_and(|hint| hint.fresh) {
            None
        } else {
            self.streams.get(&original_url, &format, unix_now())
        };
        let adoptable = |prefetch: &Prefetch, max_age: Duration| {
            !self.private
                && retry.is_none()
                && kept.is_none()
                && urls_match_for_prefetch(&prefetch.url, &original_url)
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
                .is_some_and(|prefetch| urls_match_for_prefetch(&prefetch.url, &original_url));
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
            asked_cookies: false,
            refusal_retry: retry.as_ref().is_some_and(|hint| hint.refusal_retry),
            bot_wall_detail: None,
        };
        let first_step = retry
            .as_ref()
            .map_or(AccessStep::Default, |hint| hint.start);
        let guest_allowed = retry.as_ref().is_none_or(|hint| !hint.from_guest);
        let race_guest = guest_allowed
            && self.config.mode == UrlResolverMode::System
            && self
                .mpv_options
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("ytdl-format"))
            && job.video_id.is_some()
            && kept.is_none();
        let ephemeral_guest = self.private || retry.is_some();
        self.spawn_with(
            job,
            first_step,
            AccessMaterial {
                po_token,
                ..AccessMaterial::default()
            },
            kept,
            prefetch,
            race_guest,
            ephemeral_guest,
        );
    }

    fn start_guest(&mut self, job: Job, control: Arc<ResolveControl>, ephemeral: bool) {
        let resolve = if self.private {
            // Private Session must never touch or fall back to the shared guest cache (#1331).
            self.resolve_guest_ephemeral.clone()
        } else if ephemeral {
            self.resolve_guest_ephemeral
                .clone()
                .or_else(|| self.resolve_guest.clone())
        } else {
            self.resolve_guest.clone()
        };
        let Some(resolve) = resolve else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let notify = Arc::clone(&self.notify);
        let race = GuestRace {
            receiver,
            control: Arc::clone(&control),
            request_id: job.request_id,
            max_attempts: job.max_attempts,
        };
        let step = TimedUrlStep::new(race.request_id, UrlOpenStep::GettingDirect {}, None);
        let worker = thread::Builder::new()
            .name("okp-youtube-guest".to_owned())
            .spawn(move || {
                // The stream is checked alongside its playback
                // ([`Self::begin_guest_playback`]), not before it.
                let candidate = resolve(&job.original_url, &control)
                    .filter(|_| !control.is_cancelled())
                    .map(|stream| GuestCandidate {
                        finished: Instant::now(),
                        job,
                        stream,
                    });
                if sender.send(candidate).is_ok() {
                    notify();
                }
            });
        if worker.is_ok() {
            self.guest_result = Some(race);
            set_current_step(&self.current_step, UrlOpenStep::GettingDirect {}, None);
            publish_update(&self.updates, UrlOpenUpdate::Step(step), &self.notify);
        }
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
        std::mem::take(
            &mut *self
                .updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn spawn(&mut self, job: Job, start: AccessStep, material: AccessMaterial) {
        self.spawn_with(job, start, material, None, None, false, false);
    }

    fn worker_material(&self, material: AccessMaterial) -> AccessMaterial {
        let external_cookies = if self.private {
            None
        } else {
            material
                .external_cookies
                .or_else(|| self.external_cookies.clone())
        };
        AccessMaterial {
            cookie_dir: self.cookie_dir.clone(),
            stream_check: Some(youtube_access::probe_stream),
            js_runtime: self.js_runtime_args(),
            external_cookies,
            ..material
        }
    }

    /// Run the chain from `start` on a worker thread, or hand a `kept` stream
    /// back at once: it is checked alongside playback, not before
    /// ([`Self::take_refused`] reports the check).
    #[allow(clippy::too_many_arguments)]
    fn spawn_with(
        &mut self,
        job: Job,
        start: AccessStep,
        material: AccessMaterial,
        kept: Option<ResolvedUrlStream>,
        prefetch: Option<Prefetch>,
        race_guest: bool,
        ephemeral_guest: bool,
    ) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let (control, prefetched) = prefetch.map_or_else(
            || (Arc::new(ResolveControl::new()), None),
            |prefetch| (prefetch.control, Some(prefetch.result)),
        );
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let worker_control = Arc::clone(&control);
        let inbox = Arc::clone(&self.inbox);
        let updates = Arc::clone(&self.updates);
        let current_step = Arc::clone(&self.current_step);
        let notify = Arc::clone(&self.notify);
        let material = self.worker_material(material);
        let worker_job = job.clone();

        if race_guest {
            self.start_guest(job.clone(), Arc::clone(&control), ephemeral_guest);
        }
        let guest_started = race_guest && self.guest_result.is_some();
        self.active = Some(ActiveResolution {
            generation,
            control,
        });

        let spawned = thread::Builder::new()
            .name(format!("okp-url-resolve-{generation}"))
            .spawn(move || {
                let from_cache = kept.is_some();
                let outcome = match kept {
                    Some(stream) => RecoveryOutcome {
                        result: Ok(stream),
                        tried: Vec::new(),
                        rotated_cookies: Vec::new(),
                    },
                    None => {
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
                        if let Some(receiver) = prefetched {
                            for update in receiver {
                                match update {
                                    PrefetchUpdate::Step(access) => {
                                        attempt += 1;
                                        report(access, attempt);
                                    }
                                    PrefetchUpdate::Finished(outcome) => {
                                        if matches!(
                                            outcome.result,
                                            Ok(_) | Err(UrlResolveError::BotWall { .. })
                                        ) {
                                            return finish_worker(
                                                &inbox,
                                                &worker_control,
                                                &notify,
                                                WorkerResult {
                                                    generation,
                                                    finished: Instant::now(),
                                                    job: worker_job,
                                                    outcome: *outcome,
                                                    from_cache,
                                                },
                                            );
                                        }
                                        break;
                                    }
                                }
                            }
                            attempt = worker_job.tried.len();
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
                                attempt += 1;
                                if !guest_started || access != AccessStep::Default {
                                    report(access, attempt);
                                }
                            },
                        )
                    }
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
                        from_cache,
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
        self.awaiting_tools = None;
        self.ready = None;
        self.served = None;
        if let Some(guest) = self.guest_result.take() {
            guest.control.cancel();
        }
        self.extractor_failure = None;
        self.guest_started = false;
        self.guest_metadata = None;
        self.guest_fallback = None;
        self.access_events.clear();
        self.updates = Arc::default();
        self.current_step = Arc::default();
        self.check_inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        self.inbox = Arc::default();
    }

    /// The requests and write-backs for the shell since the last call.
    pub fn take_access_events(&mut self) -> Vec<YoutubeAccessEvent> {
        std::mem::take(&mut self.access_events)
    }

    /// Collect the completed resolution if it still belongs to the active generation.
    pub fn poll(&mut self) -> Option<ResolveCompletion> {
        if self.awaiting_tools.is_some() {
            return self.poll_awaiting_tools();
        }
        if let Some(ready) = self.ready.take() {
            return self.finish_extractor(ready);
        }
        if let Some(pending) = &self.pending
            && Instant::now() >= pending.deadline
        {
            // The shell did not answer: go on as if it could not help.
            let pending = self.pending.take()?;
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
            outcome,
            from_cache,
        } = result;
        okp_core::open_trace::mark(&format!(
            "extractor finished ok={} cache={from_cache}",
            outcome.result.is_ok()
        ));
        if let Err(error) = &outcome.result {
            log_extractor_failure("Open URL", error);
        }
        // Both workers may have finished before the session woke up. Give
        // the first successful probe the open and keep the full metadata.
        let earlier_guest = if outcome.result.is_ok()
            && let Some(guest) = &self.guest_result
            && let Ok(Some(candidate)) = guest.receiver.try_recv()
            && candidate.finished < finished
        {
            Some(self.begin_guest_playback(candidate))
        } else {
            None
        };
        if let Ok(stream) = &outcome.result {
            if !from_cache && !self.private {
                self.streams
                    .insert(&job.original_url, &job.format, stream.clone(), unix_now());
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
            self.guest_fallback = outcome
                .result
                .as_ref()
                .ok()
                .map(|stream| completion(generation, &job, Ok(stream.clone())));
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
                refusal_retry: job.refusal_retry,
            });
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
            other => self.finish_extractor(completion(generation, &job, other)),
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
        match self.guest_result.as_ref()?.receiver.try_recv() {
            Ok(Some(candidate)) => Some(self.begin_guest_playback(candidate)),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                let guest = self.guest_result.take()?;
                if let Some(failure) = self.extractor_failure.take() {
                    clear_current_step(&self.current_step);
                    return Some(failure);
                }
                let step = TimedUrlStep::new(
                    guest.request_id,
                    UrlOpenStep::Resolve {
                        access: AccessStep::Default,
                    },
                    Some((1, guest.max_attempts)),
                );
                if self.open_progress_step() == Some(UrlOpenStep::GettingDirect {}) {
                    set_current_step(
                        &self.current_step,
                        UrlOpenStep::Resolve {
                            access: AccessStep::Default,
                        },
                        Some((1, guest.max_attempts)),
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
            refusal_retry: candidate.job.refusal_retry,
        });
        self.check_alongside(self.generation, &candidate.stream, |stream| {
            let check = youtube_access::check_guest_stream(stream);
            okp_core::open_trace::mark(&format!("guest stream check {check:?}"));
            check
        });
        completion(self.generation, &candidate.job, Ok(candidate.stream))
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
        let (generation, check) = self
            .check_inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()?;
        let current = self
            .served
            .as_ref()
            .is_some_and(|served| served.generation == generation);
        if !current || check == StreamCheck::Served {
            return None;
        }
        if let Some(url) = self
            .served
            .as_ref()
            .filter(|served| served.guest)
            .map(|served| served.original_url.clone())
            && self.fall_back_from_guest(&url)
        {
            return None;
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
            refusal_retry: true,
            from_guest: false,
        });
        true
    }

    fn serves(&self, url: &str) -> Option<&Served> {
        self.served.as_ref().filter(|served| {
            resolved_stream_cache::page_key(&served.original_url)
                == resolved_stream_cache::page_key(url)
        })
    }

    fn retry_served(&mut self) -> Option<String> {
        let served = self.served.take()?;
        if !served.guest {
            self.streams.remove(&served.original_url, &served.format);
        }
        self.retry_hint = Some(RetryHint {
            page: resolved_stream_cache::page_key(&served.original_url),
            fresh: !served.guest,
            start: AccessStep::Default,
            refusal_retry: true,
            from_guest: served.guest,
        });
        Some(served.original_url)
    }

    /// After a bot wall: ask the shell for the next step's material, or end
    /// the chain with what was tried.
    fn advance(
        &mut self,
        generation: u64,
        mut job: Job,
        verification_timed_out: bool,
    ) -> Option<ResolveCompletion> {
        let next = if !self.web_view || job.video_id.is_none() {
            None
        } else if !job.asked_po_token && !job.tried.contains(&AccessStep::PoToken) {
            Some(Awaiting::PoToken)
        } else if !self.private && !job.asked_cookies && !job.tried.contains(&AccessStep::SignedIn)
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
        let event = match awaiting {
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
                Awaiting::Cookies => UrlOpenStep::CheckingSignIn {},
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
        None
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
            } else {
                SignInOffer::Offered
            }
        } else if self.settings_recovery {
            if self.private {
                SignInOffer::PrivateSession
            } else if job.tried.contains(&AccessStep::SignedIn) {
                SignInOffer::AlreadySignedIn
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
                self.configure_access(*web_view, *managed_yt_dlp);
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
                let account: Vec<WebCookie> = cookies
                    .iter()
                    .filter(|cookie| youtube_access::is_account_cookie_domain(&cookie.domain))
                    .cloned()
                    .collect();
                if self.private || account.is_empty() {
                    // Private, or not signed in: the card says so instead.
                    self.ready = self.advance(pending.generation, pending.job, false);
                    (self.notify)();
                } else {
                    self.spawn(
                        pending.job,
                        AccessStep::SignedIn,
                        AccessMaterial {
                            cookies: Some(account),
                            ..AccessMaterial::default()
                        },
                    );
                }
                Ok(())
            }
        }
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

fn completion(
    generation: u64,
    job: &Job,
    outcome: Result<ResolvedUrlStream, UrlResolveError>,
) -> ResolveCompletion {
    ResolveCompletion {
        generation,
        original_url: job.original_url.clone(),
        resume_from: job.resume_from,
        request_id: job.request_id,
        outcome,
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

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Drop for SessionUrlResolver {
    fn drop(&mut self) {
        self.cancel();
        self.cancel_queue_prefetch();
    }
}

fn urls_match_for_prefetch(left: &str, right: &str) -> bool {
    okp_core::url_start::url_identity(left) == okp_core::url_start::url_identity(right)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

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
    fn guest_can_open_first_and_full_result_supplies_metadata_and_fallback() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-race");
        let executable = directory.path().join("yt-dlp");
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800","chapters":[{"start_time":0,"title":"Opening"}]}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _| Some(stream.clone())));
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

        fs::write(directory.path().join("proceed"), "").unwrap();
        let metadata = wait_for(|| {
            assert!(
                resolver.poll().is_none(),
                "metadata must not reopen playback"
            );
            resolver.take_guest_metadata()
        });
        assert_eq!(metadata.chapters[0].title.as_deref(), Some("Opening"));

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
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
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
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
for url do :; done
printf '%s\n' "$url" >> calls
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let calls = || fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
        let current = "https://www.youtube.com/watch?v=fixture0001";
        let queued = "https://www.youtube.com/watch?v=fixture0002";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        let stream = guest_fixture(current, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _| Some(stream.clone())));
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
        fs::write(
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
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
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
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.config.managed_executable = Some(executable.clone());
        let stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _| Some(stream.clone())));

        // The open dialog starts the extractor while the URL is typed.
        resolver.prefetch(Some(url));
        assert!(
            resolver.prefetch.is_some(),
            "the dialog's URL is prefetched"
        );
        resolver.start(executable, url.to_owned(), None, 21);
        assert!(resolver.prefetch.is_none(), "the open adopts the prefetch");

        // The extractor is still blocked, so only the guest stream can open.
        let opened = wait_for(|| resolver.poll());
        assert_eq!(opened.request_id, 21);
        assert_eq!(opened.outcome.unwrap().title.as_deref(), Some("Guest"));
        fs::write(directory.path().join("proceed"), "").unwrap();
    }

    #[test]
    fn a_guest_stream_the_engine_cannot_open_falls_back_to_the_racing_extractor() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-guest-fallback");
        let executable = directory.path().join("yt-dlp");
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Full","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _| Some(stream.clone())));
        resolver.start(executable.clone(), url.to_owned(), Some(3.0), 31);
        let guest = wait_for(|| resolver.poll());
        assert_eq!(guest.outcome.unwrap().title.as_deref(), Some("Guest"));

        // The engine fails the guest stream while the extractor still runs:
        // the open waits for that extractor rather than starting another.
        assert!(resolver.fall_back_from_guest(url));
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
    fn expiring_the_po_token_budget_publishes_the_next_recovery_step() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.web_view = true;
        let job = Job {
            executable: PathBuf::new(),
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
        fs::write(
            &executable,
            "#!/bin/sh\necho 'ERROR: extractor failed' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        for (status, refused) in [(206, false), (503, true)] {
            let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
            let stream = guest_fixture(url, status);
            let confirmed_extractor_failure = Arc::new(AtomicBool::new(false));
            let release = Arc::clone(&confirmed_extractor_failure);
            resolver.resolve_guest = Some(Arc::new(move |_, control| {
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
        }
    }

    #[test]
    fn refusal_retry_recovers_via_ephemeral_guest_when_extractor_hits_bot_wall() {
        let directory = okp_test_fixtures::unique_temp_dir("okp-refusal-botwall-guest");
        let executable = directory.path().join("yt-dlp");
        fs::write(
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
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let guest_stream = guest_fixture(url, 206);
        let ephemeral_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ephemeral_seen = Arc::clone(&ephemeral_calls);
        // Initial open: cached guest returns None so yt-dlp Default wins.
        resolver.resolve_guest = Some(Arc::new(|_, _| None));
        resolver.resolve_guest_ephemeral = Some(Arc::new(move |_, _| {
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
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> invocations
echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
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
        resolver.resolve_guest = Some(Arc::new(move |_, _| {
            cached_seen.fetch_add(1, Ordering::AcqRel);
            None
        }));
        resolver.resolve_guest_ephemeral = Some(Arc::new(move |_, _| {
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
        fs::write(
            &executable,
            r#"#!/bin/sh
echo 'ERROR: [youtube] fixture0001: Sign in to confirm you are not a bot.' >&2
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver.set_private(true);

        let cached_guest_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cached_seen = Arc::clone(&cached_guest_calls);
        let guest_stream = guest_fixture(url, 206);
        resolver.resolve_guest = Some(Arc::new(move |_, _| {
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
        fs::write(
            &executable,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo 1 >> invocations
while [ ! -f proceed ]; do sleep 0.02; done
printf '{"title":"Extractor","duration":50,"url":"http://127.0.0.1:9/full.mp4?expire=4102444800"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://www.youtube.com/watch?v=fixture0001";
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        let stream = guest_fixture(url, 403);
        resolver.resolve_guest = Some(Arc::new(move |_, _| Some(stream.clone())));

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
            duration: Some(50.0),
            is_live: false,
            user_agent: None,
            referrer: None,
            chapters: Vec::new(),
            thumbnail_url: None,
        }
    }

    fn wait_for<T>(mut result: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(result) = result() {
                return result;
            }
            assert!(Instant::now() < deadline, "resolve did not complete");
            thread::sleep(Duration::from_millis(10));
        }
    }
}
