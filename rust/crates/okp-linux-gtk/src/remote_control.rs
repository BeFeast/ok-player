//! OK Player Remote in the Linux shell: runs the core's server while the
//! setting is on, carries its commands to the main loop, and shows the pairing
//! code. Only one process per settings profile serves phones. A second one
//! finds the profile locked and says so in Settings.
use super::*;
use crate::jellyfin_view::{PhonePlay, VideoStart};
use okp_core::jellyfin::Jellyfin;
use okp_core::remote::{
    self, Command as RemoteCommand, FailedPlay, HostState, PairedPhone, PairingPrompt, PlayMedia,
    PlayRequest, PlaybackStatus, PlayerInfo, RemoteHost, RemoteOptions, RemoteProfile,
    RemoteServer, YoutubeAccount,
};
use std::net::Ipv4Addr;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};

mod addresses;
mod advertise;
mod pairing_dialog;
mod settings_section;
#[cfg(test)]
mod tests;

use advertise::{Advertiser, Announcement, Bus, Service};
use pairing_dialog::PairingDialog;
pub(crate) use settings_section::settings_section;

const TICK: Duration = Duration::from_millis(80);
/// A DNS-SD instance name is one DNS label.
const MAX_SERVICE_NAME: usize = 63;
const MAX_COOKIES: u64 = 2 * 1024 * 1024;
/// How long a start that failed waits before the next attempt.
const RETRY: Duration = Duration::from_secs(15);

enum Event {
    Command(RemoteCommand),
    Play(PlayRequest),
    ShowPairing(PairingPrompt),
    HidePairing(String),
}

/// What the server threads read. The main loop refreshes it on every tick.
#[derive(Default)]
struct Snapshot {
    name: String,
    state: HostState,
    jellyfin: Option<Arc<Mutex<Jellyfin>>>,
    cookies: Option<PathBuf>,
}

struct Host {
    snapshot: Mutex<Snapshot>,
    private: AtomicBool,
    events: mpsc::Sender<Event>,
}

impl Host {
    fn snapshot(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, event: Event) {
        // Fails only while the window is closing.
        let _ = self.events.send(event);
    }
}

impl RemoteHost for Host {
    fn player(&self) -> PlayerInfo {
        PlayerInfo {
            name: self.snapshot().name.clone(),
            platform: "linux".to_owned(),
            version: APP_BUILD_VERSION.to_owned(),
        }
    }

    fn addresses(&self) -> Vec<Ipv4Addr> {
        addresses::addresses()
    }

    fn private_session(&self) -> bool {
        self.private.load(Ordering::Acquire)
    }

    fn state(&self) -> HostState {
        self.snapshot().state.clone()
    }

    fn command(&self, command: RemoteCommand) {
        self.send(Event::Command(command));
    }

    fn play(&self, request: PlayRequest) {
        self.send(Event::Play(request));
    }

    fn show_pairing(&self, prompt: PairingPrompt) {
        self.send(Event::ShowPairing(prompt));
    }

    fn hide_pairing(&self, pairing_id: &str) {
        self.send(Event::HidePairing(pairing_id.to_owned()));
    }

    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        self.snapshot().jellyfin.clone()
    }

    fn youtube_account(&self) -> YoutubeAccount {
        if self.private_session() {
            return YoutubeAccount::Private;
        }
        let Some(path) = self.snapshot().cookies.clone() else {
            return YoutubeAccount::SignedOut;
        };
        read_cookies(&path).map_or(YoutubeAccount::SignedOut, |text| {
            YoutubeAccount::Cookies(okp_core::youtube_access::parse_netscape_cookie_text(&text))
        })
    }
}

fn read_cookies(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_COOKIES + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX_COOKIES).then_some(text)
}

struct Running {
    server: RemoteServer,
    advertiser: Option<Advertiser>,
    name: String,
}

impl Running {
    /// The listener is gone when this returns. A request that still waits for
    /// a media server ends on its own thread, never on the main loop.
    fn stop(mut self) {
        self.advertiser = None;
        self.server.close();
        thread::spawn(move || drop(self.server));
    }
}

/// Which source was opened in a Private Session. It can play on after the
/// session ends, and stays unnamed until another one is opened.
#[derive(Default)]
struct PrivateSource {
    /// The source the session began with, which was open before.
    before: Option<u64>,
    opened: Option<u64>,
    /// The lane that is set aside held such a source.
    parked: bool,
}

impl PrivateSource {
    fn follow(&mut self, private: bool, source: u64) {
        if !private {
            self.before = None;
        } else if *self.before.get_or_insert(source) != source {
            self.opened = Some(source);
        }
    }

    fn is(&self, source: u64) -> bool {
        self.opened == Some(source)
    }
}

/// Lives in `PlayerState`. The main loop reconciles it with the settings.
pub(crate) struct RemoteControl {
    host: Arc<Host>,
    events: Option<mpsc::Receiver<Event>>,
    profile: Option<Arc<RemoteProfile>>,
    running: Option<Running>,
    problem: Option<String>,
    retry_after: Option<Instant>,
    dialog: Option<PairingDialog>,
    /// The play a phone waits for. Another play or a stop replaces it.
    wanted_play: Option<String>,
    private_source: PrivateSource,
    closed: bool,
    port: u16,
    /// Tests keep off the system bus and the network.
    announce: bool,
    address: Ipv4Addr,
}

impl Default for RemoteControl {
    fn default() -> Self {
        let (events, receiver) = mpsc::channel();
        Self {
            host: Arc::new(Host {
                snapshot: Mutex::default(),
                private: AtomicBool::new(false),
                events,
            }),
            events: Some(receiver),
            profile: None,
            running: None,
            problem: None,
            retry_after: None,
            dialog: None,
            wanted_play: None,
            private_source: PrivateSource::default(),
            closed: false,
            port: remote::DEFAULT_PORT,
            announce: true,
            address: Ipv4Addr::UNSPECIFIED,
        }
    }
}

/// What Settings shows.
#[derive(Clone, Debug, PartialEq)]
enum Status {
    Off,
    Private,
    Problem(String),
    On {
        announcement: Announcement,
        addresses: Vec<String>,
    },
}

impl RemoteControl {
    /// Refuses requests from this moment. The next tick stops the server.
    pub(crate) fn set_private(&self, private: bool) {
        self.host.private.store(private, Ordering::Release);
    }

    /// The private session is switched while `source` is open. The next tick may see another one.
    pub(crate) fn private_switched(&mut self, enabled: bool, source: u64) {
        if !enabled {
            self.private_source.follow(true, source);
        }
        self.private_source.before = enabled.then_some(source);
    }

    /// `source` is one of a private session that is over.
    pub(crate) fn keep_unnamed(&mut self, source: u64) {
        self.private_source.opened = Some(source);
    }

    /// The player itself brings the media back as `source`: it is what it was before, also when
    /// that happens in a private session.
    pub(crate) fn same_media(&mut self, unnamed: bool, source: u64) {
        if unnamed {
            self.private_source.opened = Some(source);
        } else if self.private_source.before.is_some() {
            self.private_source.before = Some(source);
        }
    }

    /// What waited before the session is in front again.
    pub(crate) fn nothing_private_is_open(&mut self) {
        self.private_source.opened = None;
    }

    pub(crate) fn is_unnamed(&self, source: u64) -> bool {
        self.private_source.is(source)
    }

    /// `source` is set aside for the other lane.
    pub(crate) fn source_parked(&mut self, source: u64) {
        self.private_source.parked = self.private_source.is(source);
    }

    pub(crate) fn parks_unnamed(&self) -> bool {
        self.private_source.parked
    }

    /// Another source is parked than [`Self::source_parked`] saw.
    pub(crate) fn parked_again(&mut self, unnamed: bool) {
        self.private_source.parked = unnamed;
    }

    /// The window is closing. Nothing starts the server again.
    pub(crate) fn shut_down(&mut self) {
        self.closed = true;
        self.stop();
    }

    fn stop(&mut self) {
        self.dialog = None;
        self.wanted_play = None;
        if let Some(running) = self.running.take() {
            running.stop();
        }
    }

    /// Start, stop or announce again so that what runs is what is wanted.
    fn reconcile(&mut self, enabled: bool, name: &str, directory: &Path) {
        if !enabled || self.closed || self.host.private_session() {
            self.stop();
            self.problem = None;
            self.retry_after = None;
            return;
        }
        if let Some(running) = &mut self.running {
            if running.name != name {
                name.clone_into(&mut running.name);
                running.advertiser = None;
                let port = running.server.port();
                let advertiser = self.advertise(name, port);
                if let Some(running) = &mut self.running {
                    running.advertiser = advertiser;
                }
            }
            return;
        }
        if self.retry_after.is_some_and(|after| Instant::now() < after) {
            return;
        }
        match self.start(name, directory) {
            Ok(running) => {
                self.running = Some(running);
                self.problem = None;
                self.retry_after = None;
            }
            Err(problem) => {
                eprintln!("Remote control did not start: {problem}");
                self.problem = Some(problem);
                self.retry_after = Some(Instant::now() + RETRY);
            }
        }
    }

    fn start(&mut self, name: &str, directory: &Path) -> Result<Running, String> {
        let profile = self.profile(directory)?;
        let server = RemoteServer::start(
            Arc::clone(&self.host) as Arc<dyn RemoteHost>,
            profile,
            RemoteOptions {
                address: self.address,
                port: self.port,
                ..RemoteOptions::default()
            },
        )
        .map_err(|error| format!("Could not listen on the network: {error}"))?;
        let advertiser = self.advertise(name, server.port());
        Ok(Running {
            server,
            advertiser,
            name: name.to_owned(),
        })
    }

    /// Opened once and kept: the lock tells other processes who serves phones.
    fn profile(&mut self, directory: &Path) -> Result<Arc<RemoteProfile>, String> {
        if let Some(profile) = &self.profile {
            return Ok(Arc::clone(profile));
        }
        let profile = RemoteProfile::open(directory)
            .map(Arc::new)
            .map_err(|error| error.to_string())?;
        self.profile = Some(Arc::clone(&profile));
        Ok(profile)
    }

    fn advertise(&self, name: &str, port: u16) -> Option<Advertiser> {
        let profile = self.profile.as_ref().filter(|_| self.announce)?;
        Advertiser::start(
            Bus::System,
            Service {
                name: service_name(name),
                port,
                txt: remote::service_txt(&profile.player_id(), "linux"),
            },
        )
        .inspect_err(|error| eprintln!("Remote control is not announced: {error}"))
        .ok()
    }

    fn status(&self, enabled: bool) -> Status {
        if !enabled {
            return Status::Off;
        }
        if self.host.private_session() {
            return Status::Private;
        }
        let Some(running) = &self.running else {
            return Status::Problem(
                self.problem
                    .clone()
                    .unwrap_or_else(|| "Remote control is starting.".to_owned()),
            );
        };
        Status::On {
            announcement: running
                .advertiser
                .as_ref()
                .map_or(Announcement::Unavailable, Advertiser::status),
            addresses: addresses::addresses()
                .into_iter()
                .map(|address| format!("{address}:{}", running.server.port()))
                .collect(),
        }
    }

    /// A profile that was never made stays unmade: looking changes nothing.
    fn phones(&mut self, directory: &Path) -> Vec<PairedPhone> {
        if self.profile.is_none() && !RemoteProfile::exists(directory) {
            return Vec::new();
        }
        self.profile(directory)
            .map(|profile| profile.phones())
            .unwrap_or_default()
    }

    fn remove_phone(&mut self, directory: &Path, id: &str) -> Result<(), String> {
        self.profile(directory)?
            .remove(id)
            .map(drop)
            .map_err(|error| format!("Could not save the list of phones: {error}"))
    }
}

fn service_name(name: &str) -> String {
    let mut end = name.len().min(MAX_SERVICE_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

/// The chosen name, or the computer's own.
fn player_name(settings: &settings::SettingsStore) -> String {
    settings
        .remote_control_name()
        .map_or_else(computer_name, str::to_owned)
}

fn computer_name() -> String {
    let host = glib::host_name();
    match host.split('.').next() {
        Some(name) if !name.is_empty() && name != "localhost" => name.to_owned(),
        _ => "OK Player".to_owned(),
    }
}

fn directory(settings: &settings::SettingsStore) -> PathBuf {
    settings.path().with_file_name("remote")
}

pub(crate) fn connect(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    mpris: Arc<Mutex<MprisSnapshot>>,
) {
    let Some(events) = state.borrow_mut().remote.events.take() else {
        return;
    };
    let window = window.downgrade();
    let state = Rc::downgrade(state);
    let status_toast = Rc::clone(status_toast);
    glib::timeout_add_local(TICK, move || {
        let (Some(window), Some(state)) = (window.upgrade(), state.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        tick(&window, &state, &status_toast, &mpris, &events);
        glib::ControlFlow::Continue
    });
}

fn tick(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    mpris: &Mutex<MprisSnapshot>,
    events: &mpsc::Receiver<Event>,
) {
    {
        let mut state = state.borrow_mut();
        let (private, source) = (state.private_session, state.source_generation);
        state.remote.private_source.follow(private, source);
        let enabled = state.settings.remote_control_enabled();
        if !enabled && state.remote.running.is_none() && state.remote.problem.is_none() {
            return;
        }
        let name = player_name(&state.settings);
        let directory = directory(&state.settings);
        if state.remote.running.is_none() {
            // What a stopped server left behind is void, and the next one must
            // not answer its first request from an old picture.
            while events.try_recv().is_ok() {}
            publish(&state, &name, mpris);
        }
        state.remote.reconcile(enabled, &name, &directory);
        if state.remote.running.is_none() {
            return;
        }
    }
    while let Ok(event) = events.try_recv() {
        match event {
            Event::Command(command) => run_command(window, state, status_toast, command),
            Event::Play(request) => play(state, request),
            Event::ShowPairing(prompt) => {
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    // For checks without a screen. The code is void after a minute.
                    eprintln!("interaction: remote-pairing-code={}", prompt.code);
                }
                let dialog = PairingDialog::open(window, state, &prompt);
                state.borrow_mut().remote.dialog = Some(dialog);
            }
            Event::HidePairing(id) => {
                let mut state = state.borrow_mut();
                if state
                    .remote
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.is_for(&id))
                {
                    state.remote.dialog = None;
                }
            }
        }
    }
    let state = state.borrow();
    if state.remote.running.is_some() {
        publish(&state, &player_name(&state.settings), mpris);
    }
}

/// Hand the server threads a fresh picture of the player.
fn publish(state: &PlayerState, name: &str, mpris: &Mutex<MprisSnapshot>) {
    let mut playing = host_state(state, mpris);
    playing.item = state.current_url.as_deref().and_then(|stream| {
        let library = state.library.upgrade()?;
        library.playing_item(stream)
    });
    if state.remote.is_unnamed(playing.source) {
        playing.title = None;
        playing.media = None;
        playing.item = None;
        playing.artwork = None;
        playing.message = None;
    }
    let cookies = (!state.private_session
        && state.settings.youtube_cookies_source()
            == okp_core::settings::YoutubeCookiesSource::File)
        .then(|| state.settings.youtube_cookies_file())
        .flatten();
    let jellyfin = state.library.upgrade().map(|library| library.client());
    let mut snapshot = state.remote.host.snapshot();
    let failed_play = snapshot.state.failed_play.take();
    snapshot.state = HostState {
        failed_play,
        ..playing
    };
    name.clone_into(&mut snapshot.name);
    snapshot.jellyfin = jellyfin;
    snapshot.cookies = cookies;
}

/// The MPRIS snapshot plus what MPRIS has no word for.
fn host_state(state: &PlayerState, mpris: &Mutex<MprisSnapshot>) -> HostState {
    let loaded = crate::playback::has_loaded_media_state(state);
    let muted = state.volume_state.is_muted();
    let mut view = HostState {
        media: state.current_url.clone().or_else(|| {
            state
                .current_file
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        }),
        // A file has its name before the poll has seen it open.
        title: state
            .current_file
            .is_some()
            .then(|| current_media_title(state)),
        source: state.source_generation,
        volume: if muted {
            state.volume_state.remembered_nonzero()
        } else {
            state.volume_state.level()
        },
        muted,
        fullscreen: state.fullscreen_toggle.intended(),
        ..HostState::default()
    };
    let mut paused = false;
    if let Ok(snapshot) = mpris.lock()
        // Between two polls it still describes the previous source.
        && snapshot.has_media
        && loaded
        && snapshot.source_generation == state.source_generation
    {
        paused = snapshot.paused;
        view.title = Some(snapshot.title.clone());
        view.position = snapshot.position_us as f64 / 1_000_000.0;
        view.duration = snapshot.duration_us.map(|us| us as f64 / 1_000_000.0);
        view.can_seek = snapshot.duration_us.is_some();
        view.can_next = snapshot.can_go_next;
        view.can_previous = snapshot.can_go_previous;
        view.artwork = snapshot
            .art_url
            .as_ref()
            // The app's own icon stands in for a missing cover.
            .filter(|url| Some(*url) != mpris_app_icon_art_url().as_ref())
            .and_then(|url| gtk::gio::File::for_uri(url).path());
    }
    view.status = match state.media_load_state {
        network_media::MediaLoadState::Failed => PlaybackStatus::Error,
        network_media::MediaLoadState::Loading => PlaybackStatus::Opening,
        _ if !loaded => PlaybackStatus::Idle,
        _ if paused => PlaybackStatus::Paused,
        _ => PlaybackStatus::Playing,
    };
    if view.status == PlaybackStatus::Error {
        view.message = Some(failure_sentence(state));
    }
    view
}

/// The explanation the failure card shows, unless it quotes an address.
fn failure_sentence(state: &PlayerState) -> String {
    state
        .last_load_diagnostic
        .as_ref()
        .and_then(|diagnostic| diagnostic.message.lines().map(str::trim).next())
        .filter(|line| !line.is_empty() && !line.contains("://"))
        .unwrap_or("OK Player could not open this source.")
        .to_owned()
}

fn run_command(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
    command: RemoteCommand,
) {
    let mpris = match command {
        RemoteCommand::Play => MprisCommand::Play,
        RemoteCommand::Pause => MprisCommand::Pause,
        RemoteCommand::Toggle => MprisCommand::PlayPause,
        RemoteCommand::Stop => {
            state.borrow_mut().remote.wanted_play = None;
            MprisCommand::Stop
        }
        RemoteCommand::Next => MprisCommand::Next,
        RemoteCommand::Previous => MprisCommand::Previous,
        RemoteCommand::Seek(seconds) => MprisCommand::SetPosition((seconds * 1_000_000.0) as i64),
        RemoteCommand::Skip(seconds) => MprisCommand::SeekBy((seconds * 1_000_000.0) as i64),
        RemoteCommand::Volume(level) => MprisCommand::SetVolume(level / 100.0),
        RemoteCommand::Mute(muted) => {
            if state.borrow().volume_state.is_muted() != muted {
                toggle_volume_mute(state);
            }
            return;
        }
        RemoteCommand::Fullscreen(fullscreen) => {
            if state.borrow().fullscreen_toggle.intended() != fullscreen {
                toggle_fullscreen(window, state);
            }
            return;
        }
        // This player names neither its tracks nor that button to a phone yet, so none can ask.
        RemoteCommand::Track(_) | RemoteCommand::SkipIntro(_) => return,
    };
    handle_mpris_command(window, state, status_toast, mpris);
}

/// Open what the phone chose, along the path of a click in the player.
fn play(state: &Rc<RefCell<PlayerState>>, request: PlayRequest) {
    let PlayRequest {
        id, media, resume, ..
    } = request;
    state.borrow_mut().remote.wanted_play = Some(id.clone());
    match media {
        PlayMedia::Jellyfin { item, position, .. } => {
            let Some(library) = state.borrow().library.upgrade() else {
                report_failure(state, &id, "The library is not available.");
                return;
            };
            let start = if resume {
                VideoStart::Resume(position)
            } else {
                VideoStart::Beginning
            };
            let wanted_state = Rc::downgrade(state);
            let wanted_id = id.clone();
            let failed_state = Rc::downgrade(state);
            library.play_for_phone(
                item,
                start,
                PhonePlay::new(
                    move || {
                        wanted_state.upgrade().is_some_and(|state| {
                            state.borrow().remote.wanted_play.as_ref() == Some(&wanted_id)
                        })
                    },
                    move |message| {
                        if let Some(state) = failed_state.upgrade() {
                            report_failure(&state, &id, message);
                        }
                    },
                ),
            );
        }
        PlayMedia::Youtube { url } => {
            if !resume {
                state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
                    resume_seconds: Some(0.0),
                    ..LaunchDirectives::default()
                });
            }
            let refused = route_open_url_text(state, url);
            // A refused load must not hand its start to whatever opens next.
            state.borrow_mut().next_launch_directives = None;
            if let Some(message) = refused {
                report_failure(state, &id, &message);
                return;
            }
            let youtube = state.borrow().youtube.upgrade();
            if let Some(youtube) = youtube
                && let Some(played) = youtube.on_played.borrow().as_ref()
            {
                played();
            }
        }
    }
}

fn report_failure(state: &Rc<RefCell<PlayerState>>, id: &str, message: &str) {
    state.borrow().remote.host.snapshot().state.failed_play = Some(FailedPlay {
        id: id.to_owned(),
        message: message.to_owned(),
    });
}
