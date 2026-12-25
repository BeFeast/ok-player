//! Portable `ok-player://` link dispatch, companion CLI handoff parsing, and
//! Settings → Integration status projection for [`crate::Session`].
//!
//! All link parsing, target validation, focus-leak-free window presentation
//! decisions, and sanitized status wording live in shared Rust (`okp_core`).
//! Native shells only forward raw OS events/args and platform probes.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use okp_core::ok_player_uri::{
    self, Action, ActionRequest, FsProbe, PathFlavor, Plan, PlaybackSummary, QueueMode, Reason,
    Request, StdFsProbe, Target, Validated,
};
use okp_core::player::{PlaybackStatus, PlayerMachine};
use okp_core::playlist::PlaylistItem;
use okp_core::url_resolver::{self, OpenUrlPlan};
use serde::{Deserialize, Serialize};

use crate::protocol::{MediaSource, SourceKind};

pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

/// Fixed notice when `ok-player://` handling is turned off in Settings → Integration.
pub const LINK_DISABLED_MESSAGE: &str = "Link ignored: ok-player:// links are disabled in Settings";
pub const ADDED_TO_UP_NEXT_MESSAGE: &str = "Added to Up Next";
pub const PLAYS_NEXT_MESSAGE: &str = "Plays next";
pub const ALREADY_IN_UP_NEXT_MESSAGE: &str = "Already in Up Next";
pub const START_IGNORED_SUFFIX: &str = " (start time ignored)";
pub const START_DROPPED_MESSAGE: &str = "Link start time ignored: it is not a valid time";

/// Where an incoming `ok-player://` link or companion launch originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkOrigin {
    LaunchServices,
    CommandLine,
    BrowserBridge,
    OpenUrl,
}

impl LinkOrigin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LaunchServices => "Launch Services",
            Self::CommandLine => "command line",
            Self::BrowserBridge => "browser bridge",
            Self::OpenUrl => "Open URL",
        }
    }
}

/// Wire representation of a v1 `ok-player://` action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkAction {
    Open,
    Add,
    Next,
}

impl From<Action> for LinkAction {
    fn from(action: Action) -> Self {
        match action {
            Action::Open => Self::Open,
            Action::Add => Self::Add,
            Action::Next => Self::Next,
        }
    }
}

/// Cheap, pre-validation classification of a candidate URI string so a shell
/// can decide whether to raise its window without leaking target validity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkInspection {
    pub is_link: bool,
    pub action: Option<LinkAction>,
    pub presents_window: bool,
}

/// Inspect a candidate string without performing filesystem I/O or checking
/// target validity.
#[must_use]
pub fn inspect_link(uri: &str, playback: &PlaybackSummary) -> LinkInspection {
    let Some(request) = ok_player_uri::interpret(uri) else {
        return LinkInspection {
            is_link: false,
            action: None,
            presents_window: true,
        };
    };
    let action = request.action();
    LinkInspection {
        is_link: true,
        action: action.map(Into::into),
        presents_window: ok_player_uri::presents_window(action, playback),
    }
}

/// Project the current core player machine state into the link planner's summary.
/// The machine refuses a seek while the media is opening, so the planner has to know.
#[must_use]
pub(crate) fn playback_summary(machine: &PlayerMachine, end_failed: bool) -> PlaybackSummary {
    let status = machine.status();
    if end_failed
        || !matches!(
            status,
            PlaybackStatus::Opening | PlaybackStatus::Playing | PlaybackStatus::Paused
        )
    {
        return PlaybackSummary::idle();
    }
    let current = match machine.snapshot().source.as_ref() {
        Some(PlaylistItem::Local(path)) => Target::Path(path.clone().into_os_string()),
        Some(PlaylistItem::Url(url)) => Target::Url(url.clone()),
        None => return PlaybackSummary::idle(),
    };
    if status == PlaybackStatus::Opening {
        PlaybackSummary::opening(current)
    } else {
        PlaybackSummary::playing(current)
    }
}

/// Convert a validated `ok_player_uri::Target` into a session `MediaSource`.
#[must_use]
pub(crate) fn target_to_media_source(target: &Target) -> MediaSource {
    match target {
        Target::Path(path) => MediaSource::local(&PathBuf::from(path)),
        Target::Url(url) => MediaSource::url(url.clone()),
    }
}

/// Classify a companion/browser CLI positional token into a safe `MediaSource`.
/// Only valid `http`/`https` stream/page URLs and existing local regular files
/// are accepted; arbitrary schemes or non-existent tokens are skipped.
#[must_use]
pub(crate) fn classify_launch_target(token: &str) -> Option<MediaSource> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return match url_resolver::plan_open_url(trimmed, true) {
            OpenUrlPlan::PlayDirect { url } | OpenUrlPlan::PlayResolved { url } => {
                Some(MediaSource {
                    kind: SourceKind::Url,
                    location: url,
                    path_bytes: None,
                })
            }
            OpenUrlPlan::ToolingMissing { url, .. } => Some(MediaSource {
                kind: SourceKind::Url,
                location: url,
                path_bytes: None,
            }),
            OpenUrlPlan::Invalid { .. } => None,
        };
    }
    let path = Path::new(token);
    if path.is_file() {
        return Some(MediaSource {
            kind: SourceKind::Local,
            location: token.to_owned(),
            path_bytes: None,
        });
    }
    None
}

/// A shell-owned validation for a link released by an external launch queue.
pub struct LinkCheck(Receiver<Result<Validated, Reason>>);

impl LinkCheck {
    /// Start the target check away from the UI. A blocked probe does not hold later
    /// requests once the shell abandons this check at its launch deadline.
    pub fn start(
        request: ActionRequest,
        probe: &'static (dyn FsProbe + Sync),
    ) -> Result<Self, Reason> {
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("okp-link-check".to_owned())
            .spawn(move || {
                let _ = sender.send(validate_link(&request, probe));
            })
            .map_err(|_| Reason::PathUnavailable)?;
        Ok(Self(receiver))
    }

    /// A completed validation, or `None` while it is still running.
    pub fn poll(&self) -> Option<Result<Validated, Reason>> {
        match self.0.try_recv() {
            Ok(verdict) => Some(verdict),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Reason::PathUnavailable)),
        }
    }
}

fn validate_link(request: &ActionRequest, probe: &dyn FsProbe) -> Result<Validated, Reason> {
    ok_player_uri::evaluate(request, probe, PathFlavor::native())
}

/// Plan against the current playback state. A newer user open supersedes a link
/// that would replace the playback or seek it. Queue-only links still apply.
pub fn plan_link(
    validated: &Validated,
    playback: &PlaybackSummary,
    opened_since: bool,
) -> Option<Plan> {
    let plan = ok_player_uri::plan(validated, playback);
    if opened_since && matches!(plan, Plan::Open { .. } | Plan::Seek { .. }) {
        return None;
    }
    Some(plan)
}

/// Notice for a successfully queued link, including a dropped or ignored start.
pub fn queued_link_notice(mode: QueueMode, start_ignored: bool, validated: &Validated) -> String {
    let message = match mode {
        QueueMode::Append => ADDED_TO_UP_NEXT_MESSAGE,
        QueueMode::AfterCurrent => PLAYS_NEXT_MESSAGE,
    };
    let suffix = if start_ignored || validated.start_dropped() {
        START_IGNORED_SUFFIX
    } else {
        ""
    };
    format!("{message}{suffix}")
}

/// Syntactically parsed link queued for off-thread target validation.
struct PendingEval {
    request: ActionRequest,
    origin: LinkOrigin,
    user_open_serial: u64,
}

/// Result of off-thread `ok_player_uri::evaluate`, ready for ordered session execution.
pub(crate) struct EvaluatedLink {
    pub(crate) action: Action,
    pub(crate) origin: LinkOrigin,
    pub(crate) user_open_serial: u64,
    pub(crate) verdict: Result<Validated, Reason>,
}

#[derive(Default)]
struct WorkerState {
    pending: VecDeque<PendingEval>,
    completed: VecDeque<EvaluatedLink>,
    closed: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    wake: Condvar,
}

struct LinkWorker {
    shared: Arc<WorkerShared>,
    handle: Option<JoinHandle<()>>,
}

/// Ordered off-thread validator for `ok-player://` links and sanitized handoff
/// summary tracker.
pub(crate) struct SessionLinkDispatcher {
    probe: &'static (dyn FsProbe + Sync),
    notify: Notify,
    worker: Option<LinkWorker>,
    last_summary: Option<String>,
}

impl SessionLinkDispatcher {
    pub(crate) fn new(notify: Notify) -> Self {
        Self::with_probe(notify, StdFsProbe::shared())
    }

    pub(crate) fn with_probe(notify: Notify, probe: &'static (dyn FsProbe + Sync)) -> Self {
        Self {
            probe,
            notify,
            worker: None,
            last_summary: None,
        }
    }

    /// Record a strictly sanitized handoff summary (action + origin + outcome,
    /// never a raw path or URL).
    pub(crate) fn record_summary(&mut self, summary: String) {
        self.last_summary = Some(summary);
    }

    #[must_use]
    pub(crate) fn last_summary(&self) -> Option<&str> {
        self.last_summary.as_deref()
    }

    /// Queue a syntactically valid link for ordered off-thread target policy
    /// evaluation.
    pub(crate) fn enqueue(
        &mut self,
        request: ActionRequest,
        origin: LinkOrigin,
        user_open_serial: u64,
    ) {
        let worker = self.ensure_worker();
        let mut state = worker
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending.push_back(PendingEval {
            request,
            origin,
            user_open_serial,
        });
        drop(state);
        worker.shared.wake.notify_one();
    }

    /// Drain evaluated links in strict arrival order.
    pub(crate) fn poll(&mut self) -> Vec<EvaluatedLink> {
        let Some(worker) = self.worker.as_ref() else {
            return Vec::new();
        };
        let mut state = worker
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.completed.drain(..).collect()
    }

    /// Stop the worker thread and discard pending/unapplied link evaluations.
    pub(crate) fn cancel(&mut self) {
        let Some(mut worker) = self.worker.take() else {
            return;
        };
        {
            let mut state = worker
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            state.pending.clear();
            state.completed.clear();
        }
        worker.shared.wake.notify_all();
        if let Some(handle) = worker.handle.take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }

    fn ensure_worker(&mut self) -> &LinkWorker {
        if self.worker.is_none() {
            let shared = Arc::new(WorkerShared {
                state: Mutex::new(WorkerState::default()),
                wake: Condvar::new(),
            });
            let worker_shared = Arc::clone(&shared);
            let probe = self.probe;
            let notify = Arc::clone(&self.notify);
            let handle = thread::Builder::new()
                .name("okp-link-eval".to_owned())
                .spawn(move || {
                    loop {
                        let job = {
                            let mut state = worker_shared
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            while !state.closed && state.pending.is_empty() {
                                state = worker_shared
                                    .wake
                                    .wait(state)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                            if state.closed {
                                break;
                            }
                            state.pending.pop_front()
                        };
                        let Some(job) = job else {
                            continue;
                        };
                        let action = job.request.action;
                        let verdict = validate_link(&job.request, probe);
                        let mut state = worker_shared
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if state.closed {
                            break;
                        }
                        state.completed.push_back(EvaluatedLink {
                            action,
                            origin: job.origin,
                            user_open_serial: job.user_open_serial,
                            verdict,
                        });
                        drop(state);
                        notify();
                    }
                })
                .ok();
            self.worker = Some(LinkWorker { shared, handle });
        }
        self.worker.as_ref().expect("worker initialized")
    }
}

impl Drop for SessionLinkDispatcher {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Format a sanitized handoff outcome summary (never includes paths or URLs).
#[must_use]
pub(crate) fn format_handoff_summary(
    action: Option<Action>,
    origin: LinkOrigin,
    outcome: &str,
) -> String {
    let action_name = action.map_or("link", Action::as_str);
    format!("{action_name} ({}): {outcome}", origin.as_str())
}

/// Parse an `ok-player://` link into either a v1 `ActionRequest` or a fixed
/// `(Option<Action>, Reason)` rejection. Returns `None` if `uri` does not use
/// the `ok-player` scheme at all.
#[must_use]
pub fn parse_link(uri: &str) -> Option<Result<ActionRequest, (Option<Action>, Reason)>> {
    match ok_player_uri::interpret(uri)? {
        Request::Action(request) => Some(Ok(request)),
        other => Some(Err((
            other.action(),
            other.rejection().unwrap_or(Reason::InvalidAction),
        ))),
    }
}
