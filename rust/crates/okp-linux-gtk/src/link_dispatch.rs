//! Executes `ok-player:` links (#849; contract in #845, parser and policy in
//! `okp_core::ok_player_uri`).
//!
//! A link from the command line, MPRIS `OpenUri` or the Open URL dialog becomes a
//! [`LinkLaunch`] in the launch queue every other launch goes through, so it keeps its turn.
//! When the queue releases it:
//!
//! 1. the window comes forward, or the desktop's startup notification is ended without it,
//!    by the action and what plays, never by whether the link is accepted;
//! 2. a link the core already rejected shows the reason's fixed text;
//! 3. the target policy, filesystem check included, runs off the UI thread while the request
//!    stays in flight and holds every later one;
//! 4. back on the UI thread, the plan is computed against what plays at that moment and
//!    executed, and only then is the request reported applied.
//!
//! Every request writes one log line: where it came from, its action, and either the plan it
//! ran or the reason it was rejected. No path or URL from a link is logged or shown.

use okp_core::ok_player_uri::{
    self, Action, ActionRequest, FsProbe, Plan, PlaybackSummary, QueueMode, Reason, StdFsProbe,
    Target, Validated,
};

use okp_session::integration::{
    ALREADY_IN_UP_NEXT_MESSAGE, LinkCheck, START_DROPPED_MESSAGE, parse_link, plan_link,
    queued_link_notice,
};

#[cfg(test)]
use okp_session::integration::{
    ADDED_TO_UP_NEXT_MESSAGE, PLAYS_NEXT_MESSAGE, START_IGNORED_SUFFIX,
};

use super::*;

/// The toast a link shows in the Flatpak build, which does not run links in v1.
pub(crate) const FLATPAK_LINK_MESSAGE: &str = "Links are not supported in the Flatpak build";
/// The toast a link shows while the Settings switch "Open ok-player:// links" is off. The
/// switch only removes the GIO association; where `xdg-open` falls back to `xdg-mime`, a link
/// still starts the player, so the player itself refuses it.
pub(crate) const LINKS_OFF_MESSAGE: &str = "Opening links is turned off in Settings";
/// How often the UI thread looks for the answer of a running link check.
const LINK_CHECK_POLL: Duration = Duration::from_millis(10);

/// Where a link came from, for the log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkOrigin {
    CommandLine,
    Mpris,
    OpenUrl,
}

impl LinkOrigin {
    const fn as_str(self) -> &'static str {
        match self {
            Self::CommandLine => "command line",
            Self::Mpris => "MPRIS",
            Self::OpenUrl => "Open URL",
        }
    }
}

/// A link waiting in the launch queue, already parsed (parsing is pure and cheap). Whether the
/// window comes forward, whether the target passes, and what the plan is are all decided when
/// the queue releases it.
#[derive(Clone, Debug)]
pub(crate) struct LinkLaunch {
    /// The parsed request, or the action it named (if any) and why it was rejected.
    pub(crate) parsed: Result<ActionRequest, (Option<Action>, Reason)>,
    pub(crate) origin: LinkOrigin,
    /// The desktop's startup-notification id the launching process handed over.
    pub(crate) startup_id: Option<String>,
    /// Its place among the choices, from the moment it arrived. Should the user choose something
    /// after that, the link never replaces it.
    pub(crate) choice: Choice,
    /// `PlayerState::private_switches` when it arrived.
    pub(crate) private_switches: u64,
}

impl LinkLaunch {
    /// Parse `text`; `None` when it does not use the `ok-player` scheme at all.
    pub(crate) fn from_text(
        text: &str,
        origin: LinkOrigin,
        startup_id: Option<String>,
    ) -> Option<Self> {
        let parsed = parse_link(text)?;
        Some(Self {
            parsed,
            origin,
            startup_id,
            choice: Choice::default(),
            private_switches: 0,
        })
    }

    /// A command line rejected as a whole (a link together with other arguments).
    pub(crate) fn rejected_launch(reason: Reason, startup_id: Option<String>) -> Self {
        Self {
            parsed: Err((None, reason)),
            origin: LinkOrigin::CommandLine,
            startup_id,
            choice: Choice::default(),
            private_switches: 0,
        }
    }

    pub(crate) fn without_startup_id(self) -> Self {
        Self {
            startup_id: None,
            ..self
        }
    }

    /// Note the moment the link reaches the launch queue: what the user has chosen so far is
    /// older than the link, everything later is newer.
    pub(crate) fn arrive(&mut self, state: &mut PlayerState) {
        self.choice = state.last_choice.arrives();
        self.private_switches = state.private_switches;
    }

    fn action(&self) -> Option<Action> {
        match &self.parsed {
            Ok(request) => Some(request.action),
            Err((action, _)) => *action,
        }
    }

    fn ignored_keys(&self) -> &[String] {
        self.parsed
            .as_ref()
            .map_or(&[], |request| request.ignored_keys.as_slice())
    }
}

/// What the dispatcher asks of the window it serves. The application hands it the real window
/// and toast; a test records the calls.
pub(crate) trait LinkSurface {
    /// Bring the window forward, handing the desktop the launch's startup id.
    fn present(&self, startup_id: Option<&str>);
    /// End the desktop's startup notification without bringing the window forward.
    fn finish_startup(&self, startup_id: Option<&str>);
    fn toast(&self, message: &str);
}

/// Everything a released link needs besides the player state: the queue it came from, the
/// window, the filesystem probe and whether this is the Flatpak build.
#[derive(Clone)]
pub(crate) struct LinkDispatch {
    delivery: LaunchDeliveryGate,
    surface: Rc<dyn LinkSurface>,
    probe: &'static (dyn FsProbe + Sync),
    flatpak: bool,
    /// Whether the user's link switch is on, read when a link is released.
    links_enabled: Rc<dyn Fn() -> bool>,
}

impl LinkDispatch {
    /// The dispatcher of the application window, with the process-wide filesystem probe.
    pub(crate) fn for_window(
        window: &gtk::ApplicationWindow,
        status_toast: Rc<StatusToast>,
        delivery: LaunchDeliveryGate,
    ) -> Self {
        let flatpak = flatpak_install_detected(
            env::var_os("FLATPAK_ID").as_deref(),
            Path::new("/.flatpak-info").is_file(),
        );
        Self::new(
            delivery,
            Rc::new(WindowLinkSurface {
                window: window.downgrade(),
                status_toast,
            }),
            StdFsProbe::shared(),
            flatpak,
            Rc::new(|| {
                mimeapps::user_config_home()
                    .as_deref()
                    .is_none_or(integration::uri_scheme_handling_enabled)
            }),
        )
    }

    pub(crate) fn new(
        delivery: LaunchDeliveryGate,
        surface: Rc<dyn LinkSurface>,
        probe: &'static (dyn FsProbe + Sync),
        flatpak: bool,
        links_enabled: Rc<dyn Fn() -> bool>,
    ) -> Self {
        Self {
            delivery,
            surface,
            probe,
            flatpak,
            links_enabled,
        }
    }
}

struct WindowLinkSurface {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    status_toast: Rc<StatusToast>,
}

impl LinkSurface for WindowLinkSurface {
    fn present(&self, startup_id: Option<&str>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Some(startup_id) = startup_id {
            window.set_startup_id(startup_id);
        }
        window.present();
    }

    fn finish_startup(&self, startup_id: Option<&str>) {
        let (Some(startup_id), Some(window)) = (startup_id, self.window.upgrade()) else {
            return;
        };
        // Deprecated since GTK 4.10 in favour of presenting a toplevel with the id, which is
        // exactly what a link that must not raise the window cannot do.
        #[allow(deprecated)]
        gtk::prelude::WidgetExt::display(&window).notify_startup_complete(startup_id);
    }

    fn toast(&self, message: &str) {
        self.status_toast.show(message);
    }
}

/// Queue a link that arrived at runtime (MPRIS `OpenUri`, the Open URL dialog) behind every
/// launch already waiting.
pub(crate) fn dispatch_link_text(state: &Rc<RefCell<PlayerState>>, text: &str, origin: LinkOrigin) {
    let Some(link) = LinkLaunch::from_text(text, origin, None) else {
        return;
    };
    let delivery = state
        .borrow()
        .link_dispatch
        .as_ref()
        .map(|dispatch| Rc::clone(&dispatch.delivery));
    match delivery {
        Some(delivery) => deliver_launch_request(&delivery, state, LaunchRequest::Link(link)),
        None => log_link(
            origin,
            link.action(),
            "rejected: no window to serve it",
            &[],
        ),
    }
}

/// Open a local file or media URL in turn behind every launch already waiting (MPRIS
/// `OpenUri`). Without a launch queue (no window yet) it opens at once, as it always did.
pub(crate) fn deliver_open_request(state: &Rc<RefCell<PlayerState>>, item: PlaylistItem) {
    let delivery = state
        .borrow()
        .link_dispatch
        .as_ref()
        .map(|dispatch| Rc::clone(&dispatch.delivery));
    match (delivery, item) {
        (Some(delivery), item) => {
            deliver_launch_request(&delivery, state, LaunchRequest::Open(item))
        }
        (None, PlaylistItem::Local(path)) => load_media_path(state, path),
        (None, PlaylistItem::Url(url)) => load_media_url(state, url),
    }
}

/// What plays now, as the core's planner sees it.
///
/// An item counts only while the engine is loading or playing it. A source whose load failed
/// (or that the engine dropped at end of file with a failure) keeps its name in the window's
/// bookkeeping for the failure card and Retry, but nothing plays it: the player is idle, so a
/// link opens instead of seeking in it or queueing behind it. A Jellyfin title of the last start
/// that has not opened yet keeps its queue, so a link that adds something adds it there.
pub(crate) fn link_playback_summary(state: &PlayerState) -> PlaybackSummary {
    use network_media::MediaLoadState;
    if !matches!(
        state.media_load_state,
        MediaLoadState::Loading | MediaLoadState::Playing
    ) && !crate::queue_resume::title_waits(state)
    {
        return PlaybackSummary::idle();
    }
    if let Some(path) = &state.current_file {
        PlaybackSummary::playing(Target::Path(path.clone().into_os_string()))
    } else if let Some(url) = &state.current_url {
        PlaybackSummary {
            // A video that only waits for Play cannot seek: a link to it opens it, with its queue.
            seek_refused: crate::queue_resume::page_in_front(state),
            ..PlaybackSummary::playing(Target::Url(url.clone()))
        }
    } else {
        PlaybackSummary::idle()
    }
}

/// The launch queue released `link` with `ticket`: present (or not), then reject it at once or
/// start its target check off the UI thread.
pub(crate) fn start_link_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    ticket: launch_args::LaunchTicket,
    link: LinkLaunch,
) -> LaunchApply {
    let dispatch = state.borrow().link_dispatch.clone();
    let Some(dispatch) = dispatch else {
        log_link(
            link.origin,
            link.action(),
            "rejected: no window to serve it",
            &[],
        );
        return LaunchApply::Applied;
    };

    // Before anything is judged: a page must not learn from focus changes whether its link
    // was accepted, so this depends on the action and on what plays only.
    let playback = link_playback_summary(&state.borrow());
    if ok_player_uri::presents_window(link.action(), &playback) {
        dispatch.surface.present(link.startup_id.as_deref());
    } else {
        dispatch.surface.finish_startup(link.startup_id.as_deref());
    }

    if dispatch.flatpak {
        log_link(
            link.origin,
            link.action(),
            "rejected: links are not supported in the Flatpak build",
            &[],
        );
        dispatch.surface.toast(FLATPAK_LINK_MESSAGE);
        return LaunchApply::Applied;
    }
    if !(dispatch.links_enabled)() {
        log_link(
            link.origin,
            link.action(),
            "rejected: link handling is turned off in Settings",
            &[],
        );
        dispatch.surface.toast(LINKS_OFF_MESSAGE);
        return LaunchApply::Applied;
    }
    let request = match &link.parsed {
        Ok(request) => request.clone(),
        Err((action, reason)) => {
            reject_link(&dispatch, link.origin, *action, *reason, &[]);
            return LaunchApply::Applied;
        }
    };

    // The policy asks the filesystem about a local target, which can take as long as a
    // spun-down disk needs to wake: never on the UI thread.
    let check = match LinkCheck::start(request, dispatch.probe) {
        Ok(check) => check,
        Err(reason) => {
            reject_link(
                &dispatch,
                link.origin,
                link.action(),
                reason,
                link.ignored_keys(),
            );
            return LaunchApply::Applied;
        }
    };

    let delivery = Rc::clone(delivery);
    let state = Rc::clone(state);
    let mut link = Some(link);
    glib::timeout_add_local(LINK_CHECK_POLL, move || {
        let Some(verdict) = check.poll() else {
            return glib::ControlFlow::Continue;
        };
        if let Some(link) = link.take() {
            complete_link_request(&delivery, &state, ticket, link, verdict);
        }
        glib::ControlFlow::Break
    });
    LaunchApply::Pending
}

/// The target check of the link released with `ticket` answered. Apply it only while the queue
/// still holds it in flight, and only to a live player; then report it.
fn complete_link_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    ticket: launch_args::LaunchTicket,
    link: LinkLaunch,
    verdict: Result<Validated, Reason>,
) {
    if !delivery.borrow().is_in_flight(ticket) {
        // The queue gave up on it at the deadline and later requests may already have run.
        log_link(
            link.origin,
            link.action(),
            "dropped: its check finished after the queue moved on",
            &[],
        );
        return;
    }
    if state.borrow().mpv.is_none() {
        // The engine went away while the check ran (window closing, engine being rebuilt).
        // The link goes back to the head of the queue and runs once a player is ready.
        log_link(
            link.origin,
            link.action(),
            "waiting: the player went away during its check",
            &[],
        );
        cancel_launch_deadline(state);
        let next = {
            let mut delivery = delivery.borrow_mut();
            delivery.mark_player_unavailable();
            delivery.requeue(ticket, LaunchRequest::Link(link))
        };
        apply_released_launch_requests(delivery, state, next);
        return;
    }

    let dispatch = state.borrow().link_dispatch.clone();
    if let Some(dispatch) = dispatch {
        match verdict {
            Ok(validated) => execute_link(&dispatch, state, &link, &validated),
            Err(reason) => reject_link(
                &dispatch,
                link.origin,
                link.action(),
                reason,
                link.ignored_keys(),
            ),
        }
    }
    finish_launch_request(delivery, state, ticket);
}

/// Plan a validated link against what plays now and carry the plan out.
///
/// The user's later choice wins: when they chose something after the link arrived, a link that
/// would replace or seek what plays stands down. Otherwise the link is the last choice itself. A
/// queue plan always runs, and is no choice: it only adds to Up Next.
fn execute_link(
    dispatch: &LinkDispatch,
    state: &Rc<RefCell<PlayerState>>,
    link: &LinkLaunch,
    validated: &Validated,
) {
    let origin = link.origin;
    if link.private_switches != state.borrow().private_switches {
        log_link(
            origin,
            Some(validated.action()),
            "dropped: the private session was switched after it arrived",
            validated.ignored_keys(),
        );
        return;
    }
    let playback = link_playback_summary(&state.borrow());
    let opened_since = state.borrow().last_choice.has_later_than(link.choice);
    let Some(plan) = plan_link(validated, &playback, opened_since) else {
        log_link(
            origin,
            Some(validated.action()),
            "dropped: something was opened in the window after it arrived",
            validated.ignored_keys(),
        );
        return;
    };
    let open = |target, start| {
        crate::playlist_ops::counts_as_choice(state, link.choice);
        crate::playlist_ops::opens_late(state, || open_link_target(state, target, start));
    };
    let (ran, toast) = match plan {
        Plan::Open { target, start } => {
            open(target, start);
            (
                "open",
                validated
                    .start_dropped()
                    .then(|| START_DROPPED_MESSAGE.to_owned()),
            )
        }
        Plan::Seek { start } => {
            // What a private session left playing is opened anew, as by a link without a time.
            let left = {
                let state = state.borrow();
                !state.private_session && names_nothing(&state)
            };
            if left {
                open(validated.target().clone(), Some(start));
                ("open", None)
            } else {
                crate::playlist_ops::counts_as_choice(state, link.choice);
                seek_current_media_to(state, start);
                ("seek", None)
            }
        }
        Plan::Queue {
            item,
            mode,
            start_ignored,
        } => match queue_link_item(state, item.clone(), mode) {
            QueueOutcome::Queued(_) => {
                let ran = match mode {
                    QueueMode::Append => "queue (append)",
                    QueueMode::AfterCurrent => "queue (next)",
                };
                (
                    ran,
                    Some(queued_link_notice(mode, start_ignored, validated)),
                )
            }
            QueueOutcome::AlreadyQueued => (
                "queue (already queued)",
                Some(ALREADY_IN_UP_NEXT_MESSAGE.to_owned()),
            ),
            // The plan saw something loaded on this same turn, so these two only guard the
            // contract: nothing loaded falls back to opening, as an idle `add` does.
            QueueOutcome::NothingLoaded => {
                open(item, validated.start());
                ("open", None)
            }
            QueueOutcome::NothingQueueable => {
                let reason = match item {
                    Target::Path(_) => Reason::NotMediaFile,
                    Target::Url(_) => Reason::InvalidUrl,
                };
                reject_link(
                    dispatch,
                    origin,
                    Some(validated.action()),
                    reason,
                    validated.ignored_keys(),
                );
                return;
            }
        },
    };
    log_link(
        origin,
        Some(validated.action()),
        &format!("accepted: {ran}"),
        validated.ignored_keys(),
    );
    if let Some(toast) = toast {
        dispatch.surface.toast(&toast);
    }
}

/// Open a link's target through the ordinary open path, with the link's start time as the
/// explicit launch position. A local file builds the folder-sibling Up Next like a file-manager
/// open; the path is the link's own, never joined to any working directory.
fn open_link_target(state: &Rc<RefCell<PlayerState>>, target: Target, start: Option<f64>) {
    state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
        resume_seconds: start,
        ..LaunchDirectives::default()
    });
    match target {
        Target::Path(path) => load_media_path(state, PathBuf::from(path)),
        Target::Url(url) => load_link_url(state, url),
    }
    // A load that went through consumed the directives; a refused one must not hand them to
    // whatever opens next.
    state.borrow_mut().next_launch_directives = None;
}

/// Put a link's target into Up Next. A page URL is remembered so it arms the replay cache when
/// it is reached; a direct media URL never does.
fn queue_link_item(
    state: &Rc<RefCell<PlayerState>>,
    item: Target,
    mode: QueueMode,
) -> QueueOutcome {
    let mode = match mode {
        QueueMode::Append => QueueInsertMode::Append,
        QueueMode::AfterCurrent => QueueInsertMode::PlayNext,
    };
    let item = match item {
        Target::Path(path) => PlaylistItem::Local(PathBuf::from(path)),
        Target::Url(url) => PlaylistItem::Url(url),
    };
    let outcome = queue_playlist_items(state, vec![item.clone()], mode);
    if let (QueueOutcome::Queued(_), PlaylistItem::Url(url)) = (outcome, item)
        && !ok_player_uri::is_direct_media_url(&url)
    {
        state.borrow_mut().replay_on_reach.insert(url);
    }
    outcome
}

fn reject_link(
    dispatch: &LinkDispatch,
    origin: LinkOrigin,
    action: Option<Action>,
    reason: Reason,
    ignored_keys: &[String],
) {
    log_link(
        origin,
        action,
        &format!("rejected: {}", reason.as_str()),
        ignored_keys,
    );
    dispatch.surface.toast(reason.message());
}

/// The one log line of a link. `ignored_keys` are already made log-safe by the core.
fn log_link(origin: LinkOrigin, action: Option<Action>, outcome: &str, ignored_keys: &[String]) {
    let action = action.map_or("(no action)", Action::as_str);
    let origin = origin.as_str();
    if ignored_keys.is_empty() {
        eprintln!("ok-player link from {origin}: {action} {outcome}");
    } else {
        eprintln!(
            "ok-player link from {origin}: {action} {outcome}; ignored keys: {}",
            ignored_keys.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::PoisonError;
    use std::sync::atomic::{AtomicBool, Ordering};

    use okp_core::ok_player_uri::FsKind;

    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    enum Effect {
        Present(Option<String>),
        FinishStartup(Option<String>),
        Toast(String),
    }

    fn toast(message: &str) -> Effect {
        Effect::Toast(message.to_owned())
    }

    #[derive(Default)]
    struct RecordingSurface {
        effects: RefCell<Vec<Effect>>,
    }

    impl RecordingSurface {
        fn take(&self) -> Vec<Effect> {
            std::mem::take(&mut self.effects.borrow_mut())
        }
    }

    impl LinkSurface for RecordingSurface {
        fn present(&self, startup_id: Option<&str>) {
            self.effects
                .borrow_mut()
                .push(Effect::Present(startup_id.map(str::to_owned)));
        }

        fn finish_startup(&self, startup_id: Option<&str>) {
            self.effects
                .borrow_mut()
                .push(Effect::FinishStartup(startup_id.map(str::to_owned)));
        }

        fn toast(&self, message: &str) {
            self.effects.borrow_mut().push(toast(message));
        }
    }

    /// The real filesystem behind a gate the test opens, standing in for a slow disk.
    struct GatedProbe {
        open: AtomicBool,
    }

    impl GatedProbe {
        fn new(open: bool) -> &'static Self {
            Box::leak(Box::new(Self {
                open: AtomicBool::new(open),
            }))
        }

        fn open(&self) {
            self.open.store(true, Ordering::Release);
        }
    }

    impl FsProbe for GatedProbe {
        fn probe(&self, path: &Path) -> FsKind {
            let give_up = Instant::now() + Duration::from_secs(5);
            while !self.open.load(Ordering::Acquire) && Instant::now() < give_up {
                thread::sleep(Duration::from_millis(1));
            }
            StdFsProbe::shared().probe(path)
        }
    }

    const STARTUP_ID: &str = "launch-token";

    /// A player with a real engine, a launch queue that already ran an empty cold start, and a
    /// dispatcher that records what it asks of the window.
    struct Player {
        root: tempfile::TempDir,
        state: Rc<RefCell<PlayerState>>,
        delivery: LaunchDeliveryGate,
        surface: Rc<RecordingSurface>,
        links_enabled: Rc<Cell<bool>>,
    }

    impl Player {
        fn new(probe: &'static (dyn FsProbe + Sync), flatpak: bool) -> Self {
            Self::with_startup(LaunchRequest::Args(LaunchArgs::default()), probe, flatpak)
        }

        /// Not running yet: `startup` is the cold-start launch, and neither the window nor the
        /// engine is there until [`Player::become_ready`].
        fn with_startup(
            startup: LaunchRequest,
            probe: &'static (dyn FsProbe + Sync),
            flatpak: bool,
        ) -> Self {
            let root = tempfile::tempdir().expect("test folder");
            let mut settings = settings::SettingsStore::default();
            settings.set_replay_cache_enabled(true);
            let state = Rc::new(RefCell::new(PlayerState {
                history: history::HistoryStore::open_test(root.path().join("history.json")),
                settings,
                replay_cache: replay_cache::ReplayCacheRuntime::with_tool_for_tests(
                    root.path().join("replay"),
                ),
                ..PlayerState::default()
            }));
            // Open URL answers as on a host without yt-dlp, whatever this host has.
            state
                .borrow_mut()
                .url_resolver
                .configure(okp_core::url_resolver::UrlResolverMode::Missing, None, None)
                .expect("the missing mode needs no executable");
            let delivery: LaunchDeliveryGate = Rc::new(RefCell::new(
                launch_args::LaunchDelivery::with_startup(startup),
            ));
            let surface = Rc::new(RecordingSurface::default());
            let links_enabled = Rc::new(Cell::new(true));
            state.borrow_mut().link_dispatch = Some(LinkDispatch::new(
                Rc::clone(&delivery),
                Rc::clone(&surface) as Rc<dyn LinkSurface>,
                probe,
                flatpak,
                Rc::new({
                    let links_enabled = Rc::clone(&links_enabled);
                    move || links_enabled.get()
                }),
            ));
            Self {
                root,
                state,
                delivery,
                surface,
                links_enabled,
            }
        }

        fn running(probe: &'static (dyn FsProbe + Sync)) -> Self {
            let player = Self::new(probe, false);
            player.become_ready();
            player.surface.take();
            player
        }

        fn become_ready(&self) {
            mark_startup_window_mapped(&self.delivery, &self.state);
            self.state.borrow_mut().mpv =
                Some(Mpv::new().expect("libmpv is required by the existing GTK suite"));
            mark_startup_player_ready(&self.delivery, &self.state);
        }

        /// A media file in its own folder (so its folder Up Next is just itself), or with the
        /// given siblings.
        fn clip(&self, folder: &str, name: &str) -> PathBuf {
            let folder = self.root.path().join(folder);
            fs::create_dir_all(&folder).expect("clip folder");
            let path = folder.join(name);
            fs::write(&path, []).expect("clip file");
            path
        }

        /// Hand a command line to the second-instance entry point, as a forwarded launch.
        fn forward(&self, args: &[&str]) {
            deliver_command_line_launch(
                &self.delivery,
                &self.state,
                command_line_launch(
                    args.iter().map(Into::into).collect(),
                    Some(Path::new("/cwd-is-never-used")),
                    Some(STARTUP_ID.to_owned()),
                ),
            );
        }

        fn forward_link(&self, link: &str) {
            self.forward(&[link]);
        }

        fn playlist(&self) -> Vec<PlaylistItem> {
            self.state.borrow().playlist.list().items().to_vec()
        }

        fn current_file(&self) -> Option<PathBuf> {
            self.state.borrow().current_file.clone()
        }

        fn generation(&self) -> u64 {
            self.state.borrow().source_generation
        }
    }

    /// Run the main context until every launch has been applied.
    fn settle(context: &glib::MainContext, delivery: &LaunchDeliveryGate) {
        run_until(context, || delivery.borrow().is_idle());
        assert!(
            delivery.borrow().is_idle(),
            "the launch queue never settled"
        );
    }

    fn run_until(context: &glib::MainContext, mut done: impl FnMut() -> bool) {
        let give_up = Instant::now() + Duration::from_secs(5);
        while !done() && Instant::now() < give_up {
            context.iteration(false);
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn run_for(context: &glib::MainContext, duration: Duration) {
        let until = Instant::now() + duration;
        run_until(context, || Instant::now() >= until);
    }

    /// Open the gate and run the main context until the check that waited there has reported.
    /// Its timer holds the queue, which `holders` held before the check began. Left behind, the
    /// timer fires on the thread of the next test, and that ends the whole test process.
    fn let_the_late_check_answer(
        context: &glib::MainContext,
        player: &Player,
        probe: &GatedProbe,
        holders: usize,
    ) {
        assert!(
            Rc::strong_count(&player.delivery) > holders,
            "the check still waits"
        );
        probe.open();
        run_until(context, || Rc::strong_count(&player.delivery) == holders);
        assert_eq!(
            Rc::strong_count(&player.delivery),
            holders,
            "the late check never reported"
        );
    }

    /// `encodeURIComponent` of raw bytes.
    fn encode(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|&byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect()
    }

    fn path_link(action: &str, path: &Path, extra: &str) -> String {
        use std::os::unix::ffi::OsStrExt;
        format!(
            "ok-player://{action}?path={}{extra}",
            encode(path.as_os_str().as_bytes())
        )
    }

    fn url_link(action: &str, url: &str) -> String {
        format!("ok-player://{action}?url={}", encode(url.as_bytes()))
    }

    fn local(path: &Path) -> PlaylistItem {
        PlaylistItem::Local(path.to_path_buf())
    }

    fn url(url: &str) -> PlaylistItem {
        PlaylistItem::Url(url.to_owned())
    }

    /// The `file:` URI a desktop hands MPRIS `OpenUri` for a local file.
    fn file_uri(path: &Path) -> String {
        glib::filename_to_uri(path, None)
            .expect("an absolute path has a file URI")
            .to_string()
    }

    fn current_item(player: &Player) -> Option<PlaylistItem> {
        current_history_source(&player.state.borrow())
    }

    fn load_state(player: &Player) -> network_media::MediaLoadState {
        player.state.borrow().media_load_state
    }

    /// Release `link` with a short apply deadline instead of the production one, so a test can
    /// watch the queue give up on a check that does not answer in time.
    fn release_with_deadline(player: &Player, link: &str, deadline: Duration) {
        let CommandLineLaunch::Link(link) =
            command_line_launch(vec![link.into()], None, Some(STARTUP_ID.to_owned()))
        else {
            panic!("a link launch");
        };
        let released = player.delivery.borrow_mut().push(LaunchRequest::Link(link));
        drive_released_launch_requests(
            &player.delivery,
            &player.state,
            released,
            deadline,
            |delivery, state, released| {
                let launch_args::ReleasedLaunch { ticket, request } = released;
                let LaunchRequest::Link(link) = request else {
                    panic!("a link");
                };
                start_link_request(delivery, state, ticket, link)
            },
        );
    }

    macro_rules! main_context {
        ($context:ident) => {
            let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let $context = glib::MainContext::default();
            let _context_guard = $context.acquire().expect("own the main context");
        };
    }

    #[test]
    fn forwarded_links_wait_for_readiness_then_run_in_arrival_order() {
        main_context!(context);
        let player = Player::new(GatedProbe::new(true), false);
        let a = player.clip("one", "A.mkv");
        let b = player.clip("two", "B.mkv");
        // The window maps before the engine exists; two links arrive meanwhile.
        mark_startup_window_mapped(&player.delivery, &player.state);
        player.forward_link(&path_link("open", &a, ""));
        player.forward_link(&path_link("add", &b, ""));
        run_for(&context, Duration::from_millis(50));
        assert_eq!(player.current_file(), None, "no engine, nothing applied");
        assert_eq!(player.surface.take(), [], "nothing is released yet");

        player.state.borrow_mut().mpv =
            Some(Mpv::new().expect("libmpv is required by the existing GTK suite"));
        mark_startup_player_ready(&player.delivery, &player.state);
        settle(&context, &player.delivery);

        assert_eq!(player.current_file(), Some(a.clone()));
        assert_eq!(player.playlist(), [local(&a), local(&b)]);
        assert_eq!(
            player.surface.take(),
            [
                // `open` comes forward; `add` is taken off the queue while A plays, so it
                // stays behind and only ends the startup notification.
                Effect::Present(Some(STARTUP_ID.to_owned())),
                Effect::FinishStartup(Some(STARTUP_ID.to_owned())),
                toast(ADDED_TO_UP_NEXT_MESSAGE),
            ]
        );
    }

    #[test]
    fn a_cold_open_followed_by_add_yields_both_even_while_the_first_check_is_slow() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let root = tempfile::tempdir().expect("clips");
        let a = root.path().join("one/A.mkv");
        let b = root.path().join("two/B.mkv");
        for path in [&a, &b] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, []).unwrap();
        }
        let CommandLineLaunch::Link(open_a) =
            command_line_launch(vec![path_link("open", &a, "").into()], None, None)
        else {
            panic!("a link launch");
        };
        let player = Player::with_startup(LaunchRequest::Link(open_a), probe, false);
        player.forward_link(&path_link("add", &b, ""));
        player.become_ready();

        // A's check is still running: A holds B, and nothing reaches the engine.
        run_for(&context, Duration::from_millis(50));
        assert_eq!(player.current_file(), None);
        assert!(player.playlist().is_empty());
        assert!(!player.delivery.borrow().is_idle());

        probe.open();
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(a.clone()));
        assert_eq!(
            player.playlist(),
            [local(&a), local(&b)],
            "cold open A, add B"
        );
    }

    #[test]
    fn a_link_leaves_a_queue_that_waits_for_its_account_alone_or_adds_to_it() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let reference = okp_core::queue_resume::JellyfinRef {
            profile: "a".repeat(64),
            item: "00000000-0000-0000-0000-000000000003".parse().unwrap(),
            edition: "cut".to_owned(),
        };
        let film = PlaylistItem::Url(reference.unavailable_row());
        let list = okp_core::playlist::Playlist::from_items(vec![film.clone()], None, false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        crate::queue_resume::wait_for_account(&player.state, film.clone(), 77.5);
        let waits = || {
            let state = player.state.borrow();
            let shown = state.current_url.clone().map(PlaylistItem::Url);
            (shown == Some(film.clone())).then(|| state.queue_resume.place_of(&film))
        };

        // A file that is not there.
        let gone = player.root.path().join("gone.mkv");
        player.forward_link(&path_link("open", &gone, ""));
        settle(&context, &player.delivery);
        assert_eq!(waits(), Some(Some(77.5)));

        let clip = player.clip("show", "A.mkv");
        player.forward_link(&path_link("add", &clip, ""));
        settle(&context, &player.delivery);
        assert_eq!(player.playlist(), [film.clone(), local(&clip)]);
        assert_eq!(waits(), Some(Some(77.5)));

        // One that opens replaces it.
        player.forward_link(&path_link("open", &clip, ""));
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(clip.clone()));
        assert_eq!(player.state.borrow().queue_resume.place_of(&film), None);
    }

    #[test]
    fn each_action_does_what_the_contract_says_in_each_player_state() {
        main_context!(context);
        for action in ["open", "add", "next"] {
            // Not running: the link is the cold-start launch.
            let probe = GatedProbe::new(true);
            let root = tempfile::tempdir().expect("clips");
            let target = root.path().join("T.mkv");
            fs::write(&target, []).unwrap();
            let CommandLineLaunch::Link(link) =
                command_line_launch(vec![path_link(action, &target, "").into()], None, None)
            else {
                panic!("a link launch");
            };
            let cold = Player::with_startup(LaunchRequest::Link(link), probe, false);
            cold.become_ready();
            settle(&context, &cold.delivery);
            assert_eq!(
                cold.current_file(),
                Some(target.clone()),
                "{action}: not running"
            );
            assert_eq!(cold.surface.take(), [Effect::Present(None)], "{action}");

            // Running, idle: every action plays the target and comes forward.
            let idle = Player::running(probe);
            let target = idle.clip("idle", "T.mkv");
            idle.forward_link(&path_link(action, &target, ""));
            settle(&context, &idle.delivery);
            assert_eq!(idle.current_file(), Some(target.clone()), "{action}: idle");
            assert_eq!(
                idle.surface.take(),
                [Effect::Present(Some(STARTUP_ID.to_owned()))],
                "{action}: idle"
            );

            // Running, playing X out of the folder [X, Y].
            let playing = Player::running(probe);
            let x = playing.clip("show", "X.mkv");
            let y = playing.clip("show", "Y.mkv");
            let target = playing.clip("elsewhere", "T.mkv");
            load_media_path(&playing.state, x.clone());
            settle_playlist(&playing.state);
            assert_eq!(playing.playlist(), [local(&x), local(&y)]);
            playing.forward_link(&path_link(action, &target, ""));
            settle(&context, &playing.delivery);
            let effects = playing.surface.take();
            match action {
                "open" => {
                    assert_eq!(playing.current_file(), Some(target.clone()));
                    assert_eq!(effects, [Effect::Present(Some(STARTUP_ID.to_owned()))]);
                }
                "add" => {
                    assert_eq!(playing.current_file(), Some(x.clone()));
                    assert_eq!(playing.playlist(), [local(&x), local(&y), local(&target)]);
                    assert_eq!(
                        effects,
                        [
                            Effect::FinishStartup(Some(STARTUP_ID.to_owned())),
                            toast(ADDED_TO_UP_NEXT_MESSAGE),
                        ]
                    );
                }
                _ => {
                    assert_eq!(playing.current_file(), Some(x.clone()));
                    assert_eq!(playing.playlist(), [local(&x), local(&target), local(&y)]);
                    assert_eq!(
                        effects,
                        [
                            Effect::FinishStartup(Some(STARTUP_ID.to_owned())),
                            toast(PLAYS_NEXT_MESSAGE),
                        ]
                    );
                }
            }
        }
    }

    #[test]
    fn open_plays_from_the_link_start_and_builds_the_folder_up_next() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let a = player.clip("show", "A.mkv");
        let b = player.clip("show", "B.mkv");
        player.forward_link(&path_link("open", &b, "&t=1:30"));
        settle(&context, &player.delivery);
        settle_playlist(&player.state);

        let state = player.state.borrow();
        assert_eq!(state.current_file.as_deref(), Some(b.as_path()));
        assert_eq!(state.playlist.list().items(), [local(&a), local(&b)]);
        assert_eq!(
            state.pending_resume.map(|pending| pending.target),
            Some(launch_args::ResumeTarget {
                seconds: 90.0,
                origin: launch_args::ResumeOrigin::ExplicitLaunch,
            })
        );
        assert_eq!(state.next_launch_directives, None);
    }

    #[test]
    fn opening_the_current_file_with_a_start_time_seeks_instead_of_reloading() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let a = player.clip("show", "A.mkv");
        load_media_path(&player.state, a.clone());
        player.state.borrow_mut().pending_resume = None;
        let generation = player.generation();

        player.forward_link(&path_link("open", &a, "&t=42"));
        settle(&context, &player.delivery);

        let state = player.state.borrow();
        assert_eq!(state.source_generation, generation, "no reload");
        assert_eq!(state.current_file.as_deref(), Some(a.as_path()));
        assert_eq!(
            state.pending_resume,
            Some(PendingResume {
                source_generation: generation,
                target: launch_args::ResumeTarget {
                    seconds: 42.0,
                    origin: launch_args::ResumeOrigin::ExplicitLaunch,
                },
            })
        );
        drop(state);
        assert_eq!(
            player.surface.take(),
            [Effect::Present(Some(STARTUP_ID.to_owned()))]
        );
    }

    #[test]
    fn a_failed_current_item_is_reloaded_by_open_with_a_start_not_seeked_in() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let clip = player.clip("show", "A.mkv");
        let stream = "http://127.0.0.1:9/clips/A001.MP4";
        let cases = [
            (
                path_link("open", &clip, "&t=30"),
                local(&clip),
                clip.to_str().unwrap().to_owned(),
            ),
            (
                format!("{}&t=30", url_link("open", stream)),
                url(stream),
                stream.to_owned(),
            ),
        ];
        for (link, item, engine_path) in cases {
            match &item {
                PlaylistItem::Local(path) => load_media_path(&player.state, path.clone()),
                PlaylistItem::Url(url) => load_link_url(&player.state, url.clone()),
            }
            // The engine rejects the source (the camera server was asleep): the window keeps
            // its name for the failure card and Retry, but nothing plays it.
            apply_endfile_error(&player.state, 7, None, Some(&engine_path), &[]);
            assert_eq!(load_state(&player), network_media::MediaLoadState::Failed);
            let failed_generation = player.generation();
            player.surface.take();

            player.forward_link(&link);
            settle(&context, &player.delivery);

            let state = player.state.borrow();
            assert!(
                state.source_generation > failed_generation,
                "{item:?}: reloaded, not a seek stored for a source nothing plays"
            );
            assert_eq!(current_history_source(&state), Some(item.clone()));
            assert_eq!(
                state.media_load_state,
                network_media::MediaLoadState::Loading
            );
            assert_eq!(
                state.pending_resume,
                Some(PendingResume {
                    source_generation: state.source_generation,
                    target: launch_args::ResumeTarget {
                        seconds: 30.0,
                        origin: launch_args::ResumeOrigin::ExplicitLaunch,
                    },
                }),
                "{item:?}"
            );
            drop(state);
            assert_eq!(
                player.surface.take(),
                [Effect::Present(Some(STARTUP_ID.to_owned()))],
                "{item:?}"
            );
        }
    }

    #[test]
    fn after_the_current_item_failed_or_ended_add_and_next_open_and_come_forward() {
        main_context!(context);
        type Ending = fn(&Rc<RefCell<PlayerState>>, &Path);
        let endings: [(&str, Ending); 3] = [
            ("the load failed", |state, path| {
                apply_endfile_error(state, 7, None, path.to_str(), &[]);
            }),
            ("it ended with a decoder failure", |state, path| {
                assert!(apply_endfile_eof_diagnostic(
                    state,
                    None,
                    path.to_str(),
                    &["[ffmpeg/video] Decoder not found for codec hevc".to_owned()],
                ));
            }),
            // What the end-of-file event does for the last item in Up Next.
            ("it played to the end", |state, path| {
                finish_current_progress(state, None, path.to_str(), None);
                assert!(!advance_playlist_on_eof(state));
            }),
        ];
        for (ending, end) in endings {
            for action in ["add", "next"] {
                let player = Player::running(GatedProbe::new(true));
                let x = player.clip("show", "X.mkv");
                let target = player.clip("elsewhere", "T.mkv");
                load_media_path(&player.state, x.clone());
                // The folder is listed long before a real file ends; an end while it is still
                // listed waits for the listing (#895).
                settle_playlist(&player.state);
                end(&player.state, &x);

                player.forward_link(&path_link(action, &target, ""));
                settle(&context, &player.delivery);

                assert_eq!(
                    player.surface.take(),
                    [Effect::Present(Some(STARTUP_ID.to_owned()))],
                    "{action} after {ending}: as open while idle, so it comes forward"
                );
                assert_eq!(
                    player.current_file(),
                    Some(target.clone()),
                    "{action} after {ending}"
                );
                assert_eq!(
                    player.playlist(),
                    [local(&target)],
                    "{action} after {ending}"
                );
            }
        }
    }

    #[test]
    fn an_open_made_in_the_window_during_a_link_check_is_not_replaced_by_the_link() {
        main_context!(context);
        type UserOpen = fn(&Player, &Path, &Path) -> PlaylistItem;
        let user_opens: [(&str, UserOpen); 5] = [
            ("a drop or the file chooser", |player, _, film| {
                assert!(load_selected_local_paths(
                    &player.state,
                    vec![film.to_path_buf()]
                ));
                local(film)
            }),
            ("Open URL", |player, _, _| {
                let stream = "http://127.0.0.1:9/clips/film.mp4";
                assert_eq!(route_open_url_text(&player.state, stream.to_owned()), None);
                url(stream)
            }),
            ("History", |player, _, film| {
                assert!(load_history_source(&player.state, local(film)));
                local(film)
            }),
            ("Up Next", |player, sibling, _| {
                assert!(jump_playlist_index(&player.state, 1));
                local(sibling)
            }),
            ("the next-item key", |player, sibling, _| {
                assert!(navigate_playlist(&player.state, 1));
                local(sibling)
            }),
        ];
        for (how, user_open) in user_opens {
            for link_extra in ["", "&t=42"] {
                let probe = GatedProbe::new(false);
                let player = Player::running(probe);
                let x = player.clip("show", "X.mkv");
                let sibling = player.clip("show", "Y.mkv");
                let film = player.clip("films", "film.mkv");
                let abandoned = player.clip("nas", "clip.mkv");
                load_media_path(&player.state, x.clone());
                settle_playlist(&player.state);

                // A link to a disk that is spinning up; the user gives up and opens something.
                player.forward_link(&path_link("open", &abandoned, link_extra));
                run_for(&context, Duration::from_millis(20));
                let chosen = user_open(&player, &sibling, &film);
                assert_eq!(current_item(&player), Some(chosen.clone()), "{how}");
                let generation = player.generation();

                probe.open();
                settle(&context, &player.delivery);
                assert_eq!(
                    current_item(&player),
                    Some(chosen),
                    "{how}: the user's later open stays"
                );
                assert_eq!(player.generation(), generation, "{how}: nothing reloaded");
                assert_eq!(
                    player.surface.take(),
                    [Effect::Present(Some(STARTUP_ID.to_owned()))],
                    "{how}: raised by its action when released, nothing else"
                );
            }
        }

        // The same link seeking in what the user just opened stands down too.
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let film = player.clip("films", "film.mkv");
        let other = player.clip("show", "X.mkv");
        load_media_path(&player.state, other);
        player.forward_link(&path_link("open", &film, "&t=42"));
        run_for(&context, Duration::from_millis(20));
        assert!(load_selected_local_paths(&player.state, vec![film.clone()]));
        player.state.borrow_mut().pending_resume = None;
        probe.open();
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(film));
        assert_eq!(player.state.borrow().pending_resume, None, "no seek stored");
    }

    /// #1664: the check of a slow disk holds what another program asked for behind it.
    #[test]
    fn a_launch_that_waits_behind_a_link_gives_way_to_what_was_opened_in_the_window_since() {
        main_context!(context);
        for from_mpris in [false, true] {
            let probe = GatedProbe::new(false);
            let player = Player::running(probe);
            let [linked, launched, film] =
                ["linked.mkv", "launched.mkv", "film.mkv"].map(|name| player.clip("films", name));
            player.forward_link(&path_link("open", &linked, ""));
            if from_mpris {
                route_mpris_open_uri(&player.state, file_uri(&launched));
            } else {
                player.forward(&[launched.to_str().unwrap()]);
            }
            run_for(&context, Duration::from_millis(20));
            load_media_path(&player.state, film.clone());
            probe.open();
            settle(&context, &player.delivery);
            assert_eq!(player.current_file(), Some(film), "MPRIS: {from_mpris}");

            // One that comes after it opens.
            player.forward(&[launched.to_str().unwrap()]);
            settle(&context, &player.delivery);
            assert_eq!(player.current_file(), Some(launched));
        }
    }

    /// #1664: Close is the later choice.
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn close_gives_up_a_link_that_is_still_being_checked() {
        crate::tests::on_gtk_thread(|| {
            main_context!(context);
            for plays in [true, false] {
                let probe = GatedProbe::new(false);
                let player = Player::running(probe);
                let film = player.clip("films", "film.mkv");
                let linked = player.clip("nas", "linked.mkv");
                if plays {
                    load_media_path(&player.state, film);
                }
                player.forward_link(&path_link("open", &linked, ""));
                run_for(&context, Duration::from_millis(20));
                let toast = StatusToast::new();
                assert!(crate::playback::close_current_media(&player.state, &toast));
                let told = toast.label.text();
                assert!(told.ends_with("No longer waiting for the link"), "{told}");
                probe.open();
                settle(&context, &player.delivery);
                assert_eq!(current_item(&player), None, "plays: {plays}");
                assert!(!crate::playback::close_current_media(&player.state, &toast));
            }
        });
    }

    #[test]
    fn a_playlist_outliving_its_launch_ticket_opens_with_its_subtitles() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let film = player.clip("films", "film.mkv");
        let list = player.root.path().join("list.m3u");
        fs::write(&list, film.to_str().unwrap()).unwrap();
        let subtitles = vec![player.clip("films", "film.srt")];
        let args = LaunchArgs {
            playlists: vec![list],
            subtitles: subtitles.clone(),
            ..LaunchArgs::default()
        };
        let request = LaunchRequest::Args(args.clone());
        let released = player.delivery.borrow_mut().push(request).unwrap();
        assert!(apply_launch_args(&player.state, &args));
        wait_for_m3u_launch(&player.state, &player.delivery, released.ticket);
        // Retire the ticket exactly as the launch deadline does, before the first poll.
        finish_launch_request(&player.delivery, &player.state, released.ticket);
        assert!(player.delivery.borrow().is_idle());
        run_until(&context, || {
            poll_playlist(&player.state);
            player.state.borrow().m3u_opening.choice().is_none()
        });
        assert_eq!(player.current_file(), Some(film));
        assert!(
            player
                .state
                .borrow()
                .pending_subtitles
                .iter()
                .map(|file| file.path())
                .eq(subtitles.iter())
        );
    }

    #[test]
    fn a_playlist_launch_keeps_what_was_added_during_its_read() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let old = player.clip("old", "old.mkv");
        let film = player.clip("films", "film.mkv");
        let extra = player.clip("other", "extra.mkv");
        let list = player.root.path().join("list.m3u");
        fs::write(&list, film.to_str().unwrap()).unwrap();
        load_media_path(&player.state, old);
        settle_playlist(&player.state);
        player.forward(&[list.to_str().unwrap()]);
        let queued =
            queue_playlist_items(&player.state, vec![local(&extra)], QueueInsertMode::Append);
        assert_eq!(queued, QueueOutcome::Queued(1));
        run_until(&context, || {
            poll_playlist(&player.state);
            player.current_file().as_ref() == Some(&film) && player.delivery.borrow().is_idle()
        });
        assert_eq!(player.playlist(), [local(&film), local(&extra)]);
        assert!(player.delivery.borrow().is_idle());
    }

    #[test]
    fn a_playlist_behind_a_private_link_stays_private_when_read_later() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let target = player.clip("private", "target.mkv");
        let film = player.clip("films", "film.mkv");
        let list = player.root.path().join("list.m3u");
        fs::write(&list, film.to_str().unwrap()).unwrap();
        set_private_session(&mut player.state.borrow_mut(), true);
        player.forward_link(&path_link("open", &target, ""));
        player.forward(&[list.to_str().unwrap()]);
        set_private_session(&mut player.state.borrow_mut(), false);
        probe.open();
        run_until(&context, || {
            poll_playlist(&player.state);
            player.current_file().as_ref() == Some(&film) && player.delivery.borrow().is_idle()
        });
        assert_eq!(player.current_file(), Some(film.clone()));
        let state = player.state.borrow();
        assert!(state.playlist.is_private());
        assert!(state.history.is_source_suppressed(&local(&film)));
        assert!(names_nothing(&state));
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn close_in_an_empty_window_cancels_a_playlist_read() {
        crate::tests::on_gtk_thread(|| {
            main_context!(context);
            let player = Player::running(GatedProbe::new(true));
            let film = player.clip("films", "film.mkv");
            let list = player.root.path().join("list.m3u");
            fs::write(&list, film.to_str().unwrap()).unwrap();
            player.forward(&[list.to_str().unwrap()]);
            let toast = StatusToast::new();
            assert!(crate::playback::close_current_media(&player.state, &toast));
            settle(&context, &player.delivery);
            assert_eq!(player.current_file(), None);
        });
    }

    /// #1664: a film of the library, whose server has not answered, or a folder that is being read.
    #[test]
    fn a_launch_that_opens_nothing_gives_up_nothing_that_was_chosen() {
        main_context!(context);
        let names = [
            "empty.m3u",
            "broken.m3u",
            "notes.txt",
            "film.srt",
            "gone.m3u",
        ];
        for (name, from_mpris) in names
            .into_iter()
            .flat_map(|name| [(name, false), (name, true)])
            .chain([("a folder", true)])
        {
            let player = Player::running(GatedProbe::new(true));
            let folder = player.clip("films", "film.mkv");
            let target = player.root.path().join(name);
            match name {
                "a folder" => fs::create_dir(&target).unwrap(),
                "gone.m3u" => {}
                "broken.m3u" => fs::write(&target, b"\xcf\xf0\xe8.mkv\n").unwrap(),
                _ => fs::write(&target, b"").unwrap(),
            }
            assert!(load_selected_local_paths(
                &player.state,
                vec![folder.parent().unwrap().to_owned()]
            ));
            let chosen = player.state.borrow().last_choice.last();
            if from_mpris {
                route_mpris_open_uri(&player.state, file_uri(&target));
            } else {
                player.forward(&[target.to_str().unwrap()]);
            }
            settle(&context, &player.delivery);
            assert!(
                player.state.borrow().last_choice.is_last(chosen),
                "{name}, MPRIS: {from_mpris}"
            );
            settle_playlist(&player.state);
            assert_eq!(player.current_file(), Some(folder), "{name}");
        }
        // One that names a film is the later choice.
        let player = Player::running(GatedProbe::new(true));
        let film = player.clip("films", "film.mkv");
        let list = player.root.path().join("list.m3u");
        fs::write(&list, film.to_str().unwrap()).unwrap();
        let chosen = crate::playlist_ops::choose(&player.state);
        player.forward(&[list.to_str().unwrap()]);
        settle(&context, &player.delivery);
        assert!(player.state.borrow().last_choice.has_later_than(chosen));
        assert_eq!(player.current_file(), Some(film));
    }

    #[test]
    fn a_link_from_a_private_session_does_nothing_once_the_session_is_over() {
        main_context!(context);
        for action in ["open", "add", "next"] {
            for plays in [true, false] {
                let probe = GatedProbe::new(false);
                let player = Player::running(probe);
                let film = player.clip("films", "film.mkv");
                let target = player.clip("private", "target.mkv");
                if plays {
                    load_media_path(&player.state, film);
                }
                let (open, queue) = (current_item(&player), player.playlist());
                let private = |on| set_private_session(&mut player.state.borrow_mut(), on);

                private(true);
                player.forward_link(&path_link(action, &target, ""));
                private(false);
                probe.open();
                settle(&context, &player.delivery);
                assert_eq!(current_item(&player), open, "{action}");
                assert_eq!(player.playlist(), queue, "{action}");

                // Followed again without the session, it works.
                player.forward_link(&path_link(action, &target, ""));
                settle(&context, &player.delivery);
                assert!(player.playlist().contains(&local(&target)), "{action}");
            }
        }
    }

    #[test]
    fn a_file_behind_a_link_from_a_private_session_opens_after_it_as_a_private_one() {
        main_context!(context);
        for from_mpris in [false, true] {
            let probe = GatedProbe::new(false);
            let player = Player::running(probe);
            let target = player.clip("private", "target.mkv");
            let film = player.clip("films", "film.mkv");
            let private = |on| set_private_session(&mut player.state.borrow_mut(), on);
            let send = || {
                if from_mpris {
                    route_mpris_open_uri(&player.state, file_uri(&film));
                } else {
                    player.forward(&[film.to_str().unwrap()]);
                }
            };
            let is_private = || {
                let state = player.state.borrow();
                state.history.is_source_suppressed(&local(&film)) && names_nothing(&state)
            };

            private(true);
            player.forward_link(&path_link("open", &target, ""));
            send();
            assert_eq!(current_item(&player), None, "it waits behind the link");
            private(false);
            probe.open();
            settle(&context, &player.delivery);
            assert_eq!(player.current_file(), Some(film.clone()));
            assert!(is_private());

            send();
            settle(&context, &player.delivery);
            assert!(!is_private(), "opened anew");
        }
    }

    #[test]
    fn a_link_with_a_time_opens_what_a_private_session_left_playing_anew() {
        main_context!(context);
        for private in [true, false] {
            let player = Player::running(GatedProbe::new(true));
            let film = player.clip("films", "film.mkv");
            if private {
                set_private_session(&mut player.state.borrow_mut(), true);
            }
            load_media_path(&player.state, film.clone());
            set_private_session(&mut player.state.borrow_mut(), false);
            assert_eq!(names_nothing(&player.state.borrow()), private);
            let opens = player.state.borrow().source_generation;

            player.forward_link(&path_link("open", &film, "&t=42"));
            settle(&context, &player.delivery);
            assert_eq!(player.current_file(), Some(film.clone()));
            let state = player.state.borrow();
            assert!(!names_nothing(&state));
            assert!(state.history.records(&local(&film)));
            // Of any other film it only changes the place.
            assert_eq!(state.source_generation != opens, private);
            if private {
                let place = state.pending_resume.map(|resume| resume.target.seconds);
                assert_eq!(place, Some(42.0));
            }
        }
    }

    #[test]
    fn an_add_link_still_queues_behind_what_the_user_opened_during_its_check() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let x = player.clip("show", "X.mkv");
        let target = player.clip("queue", "T.mkv");
        let film = player.clip("films", "film.mkv");
        load_media_path(&player.state, x);

        player.forward_link(&path_link("add", &target, ""));
        run_for(&context, Duration::from_millis(20));
        assert!(load_selected_local_paths(&player.state, vec![film.clone()]));
        probe.open();
        settle(&context, &player.delivery);

        assert_eq!(player.current_file(), Some(film.clone()));
        assert_eq!(player.playlist(), [local(&film), local(&target)]);
        assert_eq!(
            player.surface.take(),
            [
                Effect::FinishStartup(Some(STARTUP_ID.to_owned())),
                toast(ADDED_TO_UP_NEXT_MESSAGE),
            ]
        );
    }

    #[test]
    fn opens_the_launch_queue_applies_never_make_a_later_link_stand_down() {
        main_context!(context);
        let player = Player::new(GatedProbe::new(true), false);
        let x = player.clip("one", "X.mkv");
        let a = player.clip("two", "A.mkv");
        let b = player.clip("three", "B.mkv");
        let c = player.clip("four", "C.mkv");
        // While the engine starts: a file-manager launch, a link, an MPRIS file, a link.
        mark_startup_window_mapped(&player.delivery, &player.state);
        player.forward(&[x.to_str().unwrap()]);
        player.forward_link(&path_link("open", &a, ""));
        route_mpris_open_uri(&player.state, file_uri(&b));
        player.forward_link(&path_link("open", &c, ""));

        player.state.borrow_mut().mpv =
            Some(Mpv::new().expect("libmpv is required by the existing GTK suite"));
        mark_startup_player_ready(&player.delivery, &player.state);
        settle(&context, &player.delivery);
        assert_eq!(
            player.current_file(),
            Some(c),
            "each ran in turn; the last one stays"
        );
    }

    #[test]
    fn after_the_window_closes_a_launch_behind_a_given_up_link_waits_for_an_engine() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let a = player.clip("one", "A.mkv");
        let b = player.clip("two", "B.mkv");
        let holders = Rc::strong_count(&player.delivery);
        // A link whose check outlives the apply deadline, and a file-manager launch behind it.
        release_with_deadline(
            &player,
            &path_link("open", &a, ""),
            Duration::from_millis(30),
        );
        player.forward(&[b.to_str().unwrap()]);

        // The window closes while A's check runs; then the queue gives up on A.
        let (engine, _render_loop) = detach_engine_for_close(&player.state, &player.delivery);
        run_for(&context, Duration::from_millis(100));
        assert_eq!(
            player.current_file(),
            None,
            "B is never recorded as playing with no engine to play it"
        );
        assert!(!player.delivery.borrow().is_idle(), "B waits");

        player.state.borrow_mut().mpv = engine;
        mark_startup_player_ready(&player.delivery, &player.state);
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(b.clone()));
        let_the_late_check_answer(&context, &player, probe, holders);
        assert_eq!(
            player.current_file(),
            Some(b),
            "A's late answer changes nothing"
        );
    }

    #[test]
    fn rejected_links_leave_playback_alone_and_raise_by_their_action_only() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let a = player.clip("show", "A.mkv");
        load_media_path(&player.state, a.clone());
        let generation = player.generation();
        let playlist = player.playlist();
        let missing = player.root.path().join("show/gone.mkv");
        // A film of a library that the viewer has chosen, and whose server has not answered yet.
        let film = crate::playlist_ops::choose(&player.state);
        let present = Effect::Present(Some(STARTUP_ID.to_owned()));
        let stay_behind = Effect::FinishStartup(Some(STARTUP_ID.to_owned()));

        let cases: Vec<(Vec<String>, Effect, Reason)> = vec![
            (
                vec![path_link("open", &missing, "")],
                present.clone(),
                Reason::NotFound,
            ),
            (
                vec![path_link("add", &missing, "")],
                stay_behind.clone(),
                Reason::NotFound,
            ),
            (
                vec![path_link("next", &player.root.path().join("show"), "")],
                stay_behind.clone(),
                Reason::NotMediaFile,
            ),
            (
                vec!["ok-player://open?path=%2F%2Fnas%2Fshare%2Fa.mkv".to_owned()],
                present.clone(),
                Reason::NetworkPath,
            ),
            (
                vec!["ok-player://add?url=edl%3A%2F%2Fa.mkv".to_owned()],
                stay_behind.clone(),
                Reason::UnsupportedScheme,
            ),
            (
                vec!["ok-player://open/media/list.m3u".to_owned()],
                present.clone(),
                Reason::PlaylistTarget,
            ),
            (
                vec!["ok-player://add?url=%G1".to_owned()],
                stay_behind.clone(),
                Reason::BadPercentEncoding,
            ),
            // No v1 action: raises like `open`, with the core's fixed text, never the name.
            (
                vec!["ok-player://pause".to_owned()],
                present.clone(),
                Reason::UnsupportedAction,
            ),
            (
                vec![path_link("open", &a, ""), a.display().to_string()],
                present.clone(),
                Reason::LaunchShape,
            ),
        ];
        for (args, raise, reason) in cases {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            player.forward(&args);
            settle(&context, &player.delivery);
            assert_eq!(
                player.surface.take(),
                [raise, toast(reason.message())],
                "{args:?}"
            );
            assert_eq!(
                player.generation(),
                generation,
                "{args:?}: playback untouched"
            );
            assert_eq!(player.current_file(), Some(a.clone()));
            assert_eq!(player.playlist(), playlist);
            assert!(crate::playlist_ops::is_last_choice(&player.state, film));
        }
    }

    #[test]
    fn a_dropped_or_ignored_start_time_is_noted_in_the_toast() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        let a = player.clip("one", "A.mkv");
        let b = player.clip("two", "B.mkv");
        let c = player.clip("three", "C.mkv");

        player.forward_link(&path_link("open", &a, "&t=%ZZ"));
        player.forward_link(&path_link("add", &b, "&t=30"));
        player.forward_link(&path_link("next", &c, "&t=soon"));
        settle(&context, &player.delivery);

        let toasts = player
            .surface
            .take()
            .into_iter()
            .filter(|effect| matches!(effect, Effect::Toast(_)))
            .collect::<Vec<_>>();
        assert_eq!(
            toasts,
            [
                toast(START_DROPPED_MESSAGE),
                toast(&format!("{ADDED_TO_UP_NEXT_MESSAGE}{START_IGNORED_SUFFIX}")),
                toast(&format!("{PLAYS_NEXT_MESSAGE}{START_IGNORED_SUFFIX}")),
            ]
        );
        assert_eq!(player.playlist(), [local(&a), local(&c), local(&b)]);
    }

    #[test]
    fn direct_media_urls_from_links_never_arm_the_replay_cache_but_page_urls_do() {
        main_context!(context);
        // A closed port on the loopback address: nothing is fetched while the test runs.
        let direct = "http://127.0.0.1:9/clips/A001.MP4";
        let page = "http://127.0.0.1:9/watch?v=one";
        let armed = |player: &Player| {
            player
                .state
                .borrow()
                .replay_cache
                .armed_url()
                .map(str::to_owned)
        };

        let player = Player::running(GatedProbe::new(true));
        player.forward_link(&url_link("open", direct));
        settle(&context, &player.delivery);
        assert_eq!(player.state.borrow().current_url.as_deref(), Some(direct));
        assert_eq!(
            armed(&player),
            None,
            "a direct media URL streams, never copies"
        );

        player.forward_link(&url_link("open", page));
        settle(&context, &player.delivery);
        assert_eq!(player.state.borrow().current_url.as_deref(), Some(page));
        assert_eq!(
            armed(&player).as_deref(),
            Some(page),
            "a page URL as before"
        );

        // Queued from links while the page plays: each is judged when Up Next reaches it.
        let queued_direct = "http://127.0.0.1:9/clips/B002.mov";
        let queued_page = "http://127.0.0.1:9/watch?v=two";
        player.forward_link(&url_link("add", queued_direct));
        player.forward_link(&url_link("add", queued_page));
        settle(&context, &player.delivery);
        assert!(navigate_playlist(&player.state, 1));
        assert_eq!(
            player.state.borrow().current_url.as_deref(),
            Some(queued_direct)
        );
        assert_eq!(armed(&player), None);
        assert!(navigate_playlist(&player.state, 1));
        assert_eq!(
            player.state.borrow().current_url.as_deref(),
            Some(queued_page)
        );
        assert_eq!(armed(&player).as_deref(), Some(queued_page));

        // Outside links nothing changed: an ordinary URL open still arms, direct or not.
        load_media_url(&player.state, direct.to_owned());
        assert_eq!(armed(&player).as_deref(), Some(direct));
    }

    #[test]
    fn links_turned_off_in_settings_are_refused_from_every_entry_point() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        player.links_enabled.set(false);
        let a = player.clip("one", "A.mkv");

        // A forwarded launch (argv / second instance), MPRIS OpenUri and Open URL.
        player.forward_link(&path_link("open", &a, ""));
        settle(&context, &player.delivery);
        route_mpris_open_uri(&player.state, path_link("open", &a, ""));
        settle(&context, &player.delivery);
        assert_eq!(
            route_open_url_text(&player.state, path_link("add", &a, "")),
            None
        );
        settle(&context, &player.delivery);

        assert_eq!(
            player.current_file(),
            None,
            "nothing may play while links are off"
        );
        let toasts = player
            .surface
            .take()
            .into_iter()
            .filter(|effect| matches!(effect, Effect::Toast(_)))
            .collect::<Vec<_>>();
        assert_eq!(toasts, vec![toast(LINKS_OFF_MESSAGE); 3]);

        // Turning the switch back on lets the same link through.
        player.links_enabled.set(true);
        player.forward_link(&path_link("open", &a, ""));
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(a));
    }

    #[test]
    fn the_flatpak_build_says_links_are_unsupported_and_runs_nothing() {
        main_context!(context);
        let player = Player::new(GatedProbe::new(true), true);
        player.become_ready();
        player.surface.take();
        let a = player.clip("one", "A.mkv");
        player.forward_link(&path_link("open", &a, ""));
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), None);
        assert_eq!(
            player.surface.take(),
            [
                Effect::Present(Some(STARTUP_ID.to_owned())),
                toast(FLATPAK_LINK_MESSAGE),
            ]
        );
    }

    #[test]
    fn mpris_open_uri_and_open_url_wait_their_turn_behind_a_running_link_check() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let a = player.clip("one", "A.mkv");
        let b = player.clip("two", "B.mkv");
        let c = player.clip("three", "C.mkv");
        let d = "http://127.0.0.1:9/clips/D.mp4";

        // A link pasted into Open URL is checked. Meanwhile MPRIS opens a stream, then a file,
        // then sends a link of its own, each through the handlers' own routing.
        assert_eq!(
            route_open_url_text(&player.state, path_link("open", &a, "")),
            None
        );
        route_mpris_open_uri(&player.state, d.to_owned());
        route_mpris_open_uri(&player.state, file_uri(&b));
        route_mpris_open_uri(&player.state, path_link("add", &c, ""));
        run_for(&context, Duration::from_millis(50));
        assert_eq!(current_item(&player), None, "every OpenUri waits behind A");

        probe.open();
        settle(&context, &player.delivery);
        assert_eq!(
            player.current_file(),
            Some(b.clone()),
            "A, then D and B replace it in turn"
        );
        assert_eq!(player.playlist(), [local(&b), local(&c)], "then C is added");
    }

    #[test]
    fn open_url_runs_links_in_turn_before_youtube_classification_and_streams_at_once() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let playing = player.clip("show", "X.mkv");
        load_media_path(&player.state, playing.clone());
        let a = player.clip("one", "A.mkv");
        player.forward_link(&path_link("add", &a, ""));

        // Text that is not a link gets the dialog's own answers, without the queue.
        assert_eq!(
            route_open_url_text(&player.state, "https://youtu.be/abc123".to_owned()),
            Some(youtube_open::tooling_missing_notice())
        );
        assert_eq!(
            route_open_url_text(&player.state, "not a stream".to_owned()),
            Some("Enter a valid stream URL".to_owned())
        );
        // A link is never read as a YouTube or stream URL: it waits behind the add link.
        let youtube = "https://youtu.be/abc123";
        assert_eq!(
            route_open_url_text(&player.state, url_link("next", youtube)),
            None
        );
        assert_eq!(player.current_file(), Some(playing.clone()));
        assert_eq!(player.playlist(), [local(&playing)]);

        probe.open();
        settle(&context, &player.delivery);
        assert_eq!(
            player.playlist(),
            [local(&playing), url(youtube), local(&a)],
            "A appended, then the pasted link plays next"
        );

        // A stream URL is the user's own open: it plays at once.
        let stream = "http://127.0.0.1:9/clips/E.mp4";
        assert_eq!(route_open_url_text(&player.state, stream.to_owned()), None);
        assert_eq!(current_item(&player), Some(url(stream)));
    }

    #[test]
    fn a_link_whose_player_goes_away_during_its_check_runs_on_the_next_player() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let a = player.clip("one", "A.mkv");
        player.forward_link(&path_link("open", &a, ""));
        assert_eq!(
            player.surface.take(),
            [Effect::Present(Some(STARTUP_ID.to_owned()))]
        );

        // The window closes while A's check runs.
        let (engine, _render_loop) = detach_engine_for_close(&player.state, &player.delivery);
        probe.open();
        run_for(&context, Duration::from_millis(100));
        assert_eq!(player.current_file(), None, "never applied to no engine");
        assert!(!player.delivery.borrow().is_idle(), "A waits at the head");

        player.state.borrow_mut().mpv = engine;
        mark_startup_player_ready(&player.delivery, &player.state);
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), Some(a));
    }

    #[test]
    fn a_link_check_that_outlives_the_deadline_is_dropped_and_the_queue_moves_on() {
        main_context!(context);
        let probe = GatedProbe::new(false);
        let player = Player::running(probe);
        let a = player.clip("one", "A.mkv");
        let page = "http://127.0.0.1:9/watch?v=later";
        let holders = Rc::strong_count(&player.delivery);

        release_with_deadline(
            &player,
            &path_link("open", &a, ""),
            Duration::from_millis(30),
        );
        // B arrives behind A; the queue gives up on A at the deadline and runs B.
        player.forward_link(&url_link("open", page));
        settle(&context, &player.delivery);
        assert_eq!(player.state.borrow().current_url.as_deref(), Some(page));

        // A's check answers at last: its stale ticket changes nothing.
        let generation = player.generation();
        let_the_late_check_answer(&context, &player, probe, holders);
        assert_eq!(player.generation(), generation);
        assert_eq!(player.state.borrow().current_url.as_deref(), Some(page));
        assert_eq!(player.current_file(), None);
    }

    #[test]
    fn a_link_never_joins_its_path_to_the_working_directory() {
        main_context!(context);
        let player = Player::running(GatedProbe::new(true));
        player.forward_link("ok-player://open?path=clips%2FA.mkv");
        settle(&context, &player.delivery);
        assert_eq!(player.current_file(), None);
        assert!(
            player
                .surface
                .take()
                .contains(&toast(Reason::RelativePath.message()))
        );
    }

    #[test]
    fn a_file_behind_a_private_link_starts_anew_and_stays_out_of_history_after_the_session() {
        main_context!(context);
        for (known_before, via_mpris) in [(false, false), (true, false), (true, true)] {
            let probe = GatedProbe::new(false);
            let player = Player::running(probe);
            let target = player.clip("private", "target.mkv");
            let film = player.clip("films", "film.mkv");
            let source = local(&film);
            if known_before {
                let mut state = player.state.borrow_mut();
                state.history.record_source_with_title(
                    &source,
                    120.0,
                    600.0,
                    false,
                    false,
                    okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
                );
                state.history.record_source_preferences(
                    &source,
                    history::PlaybackPreferences {
                        subtitle_enabled: Some(true),
                        subtitle_track_id: Some(2),
                        ..history::PlaybackPreferences::default()
                    },
                    false,
                );
                let _ = state.history.poll_events();
            }

            set_private_session(&mut player.state.borrow_mut(), true);
            player.forward_link(&path_link("open", &target, ""));
            if via_mpris {
                crate::mpris::route_mpris_open_uri(&player.state, local_file_uri(&film));
            } else {
                player.forward(&[film.to_str().unwrap()]);
            }
            set_private_session(&mut player.state.borrow_mut(), false);
            probe.open();
            settle(&context, &player.delivery);
            settle_playlist(&player.state);

            assert_eq!(player.current_file(), Some(film.clone()));
            let mut state = player.state.borrow_mut();
            assert!(state.playlist.is_private());
            assert!(names_nothing(&state));
            assert!(state.remote.is_unnamed(state.source_generation));
            assert!(!state.history.records(&source));
            assert_eq!(
                state.pending_resume, None,
                "known_before={known_before}, via_mpris={via_mpris}"
            );
            let followed = state.history.refresh(okp_session::history::EngineReport {
                loaded: true,
                status: okp_core::player::PlaybackStatus::Playing,
                duration: Some(600.0),
                ..okp_session::history::EngineReport::default()
            });
            assert_eq!(followed.apply, None);
            assert!(
                !state.history.poll_events().iter().any(|event| matches!(
                    event,
                    okp_session::history::HistoryEvent::Resumed { .. }
                ))
            );
            let _ = state.history.refresh(okp_session::history::EngineReport {
                loaded: false,
                status: okp_core::player::PlaybackStatus::Paused,
                time_pos: Some(240.0),
                duration: Some(600.0),
                ..okp_session::history::EngineReport::default()
            });
            assert_eq!(
                state.history.resume_position_for_source(&source),
                known_before.then_some(120.0)
            );
        }
    }
}
