//! Send to Scribe: the audio of the playing public YouTube video goes to the user's
//! Scribe server for transcription.
//!
//! `okp_core::subtitle_services` owns the request: the audio fetch, the
//! server check, the upload and the timed transcript. This shell presents one window,
//! runs the calls off the main loop and adds the finished subtitles to the player.

use super::*;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use okp_core::scribe_route::{ScribeRoute, server_beside, server_is_known, server_origin};
use okp_core::subtitle_services::{CANCELED, ServerAnswer, SubtitleServices, ask_server};
use okp_core::youtube_access::YoutubeVideo;
use okp_session::transcription_audio::TranscriptionAudioTools;
use serde_json::{Value, json};

/// How long the server field rests before the address is checked.
const CHECK_DELAY: Duration = Duration::from_millis(600);
const JOB_POLL: Duration = Duration::from_secs(5);
const PRIVATE_POLL: Duration = Duration::from_millis(500);
/// Three hours: a long video is transcribed well within it.
const JOB_POLLS: usize = 2160;
/// Between two looks at what the core knows of a job.
const WATCH: Duration = Duration::from_secs(1);
mod button;
mod jobs;
pub(crate) use button::connect_scribe_button;
pub(crate) use jobs::connect_scribe_jobs;

/// Whether the transcript of a sent video can come after a restart too: a token is kept only as
/// long as the player runs.
fn how_it_comes(lasting: bool) -> &'static str {
    if lasting {
        "You can close this window and the player. The transcript joins this video by itself."
    } else {
        "You can close this window. The transcript joins this video by itself while the player runs. After a restart, open this window again and enter the token."
    }
}

/// Why an attempt ended, for the banner.
#[derive(Debug, PartialEq, Eq)]
struct Problem {
    title: &'static str,
    message: String,
}

const NOT_SENT: &str = "This video was not sent";
const MAY_HAVE: &str = "Scribe may already have this video";

impl From<String> for Problem {
    fn from(message: String) -> Self {
        Self {
            title: NOT_SENT,
            message,
        }
    }
}

const INTERRUPTED: &str = "The request was interrupted. Try again.";
const PRIVACY: &str = "OK Player fetches the audio and sends it to your Scribe server with the video \
     title. YouTube cookies from Settings may be used for the fetch; Scribe never gets them. \
     Scribe keeps the audio in its library. Transcription may cost money.";

/// One window for each video of this run, and the subtitle files they added to playback.
/// A sent video keeps its window, so asking again shows its transcript, not a second job.
#[derive(Default)]
pub(crate) struct ScribeSendRuntime {
    dialogs: Vec<Rc<ScribeSendDialog>>,
    subtitles: Vec<tempfile::TempPath>,
    jobs: jobs::Jobs,
}

impl ScribeSendRuntime {
    /// A private session sends nothing: stop a fetch or an unfinished upload. A job that
    /// Scribe already has is only not asked about until the session ends.
    pub(crate) fn stop(&self) {
        for dialog in &self.dialogs {
            if dialog.sending.get() {
                dialog.cancel_sending();
            }
        }
    }

    /// The history is cleared: the list of sent videos and their texts go too. What is being sent
    /// is stopped, or it would come back into the list.
    pub(crate) fn clear(&mut self) -> std::io::Result<()> {
        self.stop();
        // The windows know nothing of their videos any more: the next press asks as the first did.
        let dialogs = self.dialogs.clone();
        for dialog in &dialogs {
            dialog.begin();
            dialog.sending.set(false);
        }
        if !dialogs.is_empty() {
            // The player is borrowed here, and widgets may look at it.
            glib::idle_add_local_once(move || dialogs.iter().for_each(|dialog| dialog.reset()));
        }
        self.jobs.clear()
    }

    fn dialog(&self, page: &str) -> Option<Rc<ScribeSendDialog>> {
        self.dialogs
            .iter()
            .find(|dialog| dialog.page == page)
            .cloned()
    }
}

/// On window close: stop the fetch or upload and remove the temporary files. The worker
/// comes back once the running request has let go of the audio.
pub(crate) fn shutdown_scribe_send(
    state: &Rc<RefCell<PlayerState>>,
) -> Option<std::thread::JoinHandle<()>> {
    let runtime = std::mem::take(&mut state.borrow_mut().scribe_send);
    drop(runtime.subtitles);
    if runtime.dialogs.is_empty() {
        return None;
    }
    runtime.dialogs.iter().for_each(|dialog| dialog.shut());
    let services: Vec<_> = runtime
        .dialogs
        .iter()
        .map(|dialog| Arc::clone(&dialog.services))
        .collect();
    std::thread::Builder::new()
        .name("okp-scribe-shutdown".to_owned())
        .spawn(move || {
            // The lock is free only after the running request ended.
            for services in services {
                services
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .request(br#"{"action":"discard","youtube":true,"private":true}"#);
            }
        })
        .ok()
}

/// The page of the playing video, if it is one public YouTube video.
pub(crate) fn current_youtube_page(state: &PlayerState) -> Option<String> {
    let url = state.current_url.as_deref()?;
    YoutubeVideo::from_page(url, None, None).map(|video| video.page_url)
}

struct ScribeSendDialog {
    window: gtk::Window,
    page: String,
    title: String,
    duration: f64,
    services: Arc<Mutex<SubtitleServices>>,
    /// Stops the request that runs now. The core clears it when it prepares an upload.
    cancel: Arc<AtomicBool>,
    /// This attempt was canceled; only the next Send clears it.
    canceled: Cell<bool>,
    /// The window is gone or the player quits: follow nothing any more.
    shut: Cell<bool>,
    /// Scribe may have this video already. The viewer has been told; Send sends it all the same.
    again: Cell<bool>,
    /// Counts the attempts and what ends them. An earlier one changes nothing any more.
    attempt: Cell<u64>,
    /// The text of a remembered job, on this computer.
    text: RefCell<Option<PathBuf>>,
    config_dir: Option<PathBuf>,
    connection: gtk::Box,
    server: gtk::Entry,
    token: gtk::PasswordEntry,
    /// What the server said about the typed address, and which check is the latest.
    checked: gtk::Label,
    check: Cell<u64>,
    progress_box: gtk::Box,
    progress: gtk::Label,
    banner: gtk::Box,
    banner_title: gtk::Label,
    banner_detail: gtk::Label,
    open: gtk::Button,
    queue: gtk::Button,
    load: gtk::Button,
    stop: gtk::Button,
    forget: gtk::Button,
    send: gtk::Button,
    /// Audio is being fetched or uploaded; Cancel still keeps it from Scribe.
    sending: Cell<bool>,
    /// Scribe accepted the audio and is working on it.
    watching: Cell<bool>,
    link: RefCell<Option<String>>,
    /// The server that has the audio.
    origin: RefCell<String>,
    transcript: Cell<Option<u64>>,
}

/// How a request proves itself to the server.
#[derive(Clone)]
struct Access {
    server: String,
    token: String,
    ip: Option<std::net::Ipv4Addr>,
}

impl ScribeSendDialog {
    fn cancel_sending(&self) {
        self.canceled.set(true);
        self.cancel.store(true, Ordering::Release);
    }

    fn shut(&self) {
        self.shut.set(true);
        self.cancel_sending();
    }

    fn check_canceled(&self) -> Result<(), String> {
        if self.canceled.get() {
            return Err(CANCELED.to_owned());
        }
        Ok(())
    }

    /// Begin something new. What an earlier attempt still does is over.
    fn begin(&self) -> u64 {
        self.attempt.set(self.attempt.get() + 1);
        self.link.replace(None);
        self.transcript.set(None);
        self.text.replace(None);
        self.again.set(false);
        self.attempt.get()
    }

    /// As a window that has sent nothing yet.
    fn reset(&self) {
        self.begin();
        self.watching.set(false);
        self.canceled.set(false);
        self.banner_title.set_text("");
        self.banner.set_visible(false);
        self.sync();
    }

    fn busy(&self) -> bool {
        self.sending.get() || self.watching.get()
    }

    fn sync(&self) {
        let sending = self.sending.get();
        let sent = self.link.borrow().is_some();
        let again = self.again.get() && !self.busy();
        self.connection
            .set_visible(!self.busy() && (!sent || again));
        self.progress_box.set_visible(self.busy());
        self.stop.set_visible(sending);
        self.send.set_visible(!self.busy() && (!sent || again));
        self.send
            .set_label(if again { "Send Again" } else { "Send" });
        self.send
            .set_sensitive(!self.server.text().trim().is_empty());
        self.open.set_visible(sent);
        self.queue.set_visible(sent || again);
        self.forget.set_visible((sent && !sending) || again);
        self.load.set_visible(self.transcript.get().is_some());
    }

    fn step(&self, text: &str) {
        self.progress.set_text(text);
        self.sync();
    }

    fn notice(&self, kind: &str, title: &str, detail: &str) {
        for known in ["danger", "warning", "accent"] {
            self.banner
                .remove_css_class(&format!("okp-clip-export-banner-{known}"));
        }
        self.banner
            .add_css_class(&format!("okp-clip-export-banner-{kind}"));
        self.banner_title.set_text(title);
        self.banner_detail.set_text(detail);
        self.banner_detail.set_visible(!detail.is_empty());
        self.banner.set_visible(true);
        self.sync();
    }

    /// Ask the typed server, before anything is sent, whether it answers. The token stays
    /// here: only Send shows it, to the address that was typed to the end.
    async fn check_server(&self, state: &Rc<RefCell<PlayerState>>) {
        let turn = self.check.get() + 1;
        self.check.set(turn);
        self.checked.set_text("");
        if self.server.text().trim().is_empty() {
            return;
        }
        glib::timeout_future(CHECK_DELAY).await;
        let current = || {
            self.check.get() == turn
                && !self.busy()
                && self.link.borrow().is_none()
                && !is_private(state)
        };
        if !current() {
            return;
        }
        self.checked.set_text("Checking the server…");
        let server = server_origin(&self.server.text());
        let name = server.clone();
        let known = gtk::gio::spawn_blocking(move || server_is_known(&name))
            .await
            .unwrap_or_default();
        if !current() {
            return;
        }
        let answer = if known {
            let ip = self.trusted_ip(&server).await;
            if !current() {
                return;
            }
            // Not through the window's services: a silent server must not hold up Send.
            gtk::gio::spawn_blocking(move || ask_server(&server, ip))
                .await
                .unwrap_or(Err(INTERRUPTED))
        } else {
            Err("No server answers at this address. Check the spelling.")
        };
        if current() {
            self.checked.set_text(match answer {
                Ok(ServerAnswer::Trusted) => "✓ Scribe answers. You can send.",
                Ok(ServerAnswer::WantsToken) => "This server asks for an access token.",
                Err(message) => message,
            });
        }
    }

    /// On a device that never sent anything, look for a Scribe next to the user's Jellyfin
    /// server on the private network. The user still presses Send.
    async fn find_server(&self, state: &Rc<RefCell<PlayerState>>, media_server: Option<String>) {
        let Some(server) = media_server.as_deref().and_then(server_beside) else {
            return;
        };
        let Some(ip) = self.trusted_ip(&server).await else {
            return;
        };
        if is_private(state) {
            return;
        }
        let asked = server.clone();
        let answer = gtk::gio::spawn_blocking(move || ask_server(&asked, Some(ip)))
            .await
            .unwrap_or(Err(INTERRUPTED));
        self.offer_server(&server, answer);
    }

    /// Fill in a found server, unless the user is already typing one.
    fn offer_server(&self, server: &str, answer: Result<ServerAnswer, &'static str>) {
        if answer == Ok(ServerAnswer::Trusted)
            && self.server.text().is_empty()
            && self.window.is_visible()
        {
            self.server.set_text(server);
            self.send.grab_focus();
        }
    }

    /// One call to the core, off the main loop.
    async fn request(&self, private: bool, mut action: Value) -> Result<Value, String> {
        action["youtube"] = true.into();
        action["private"] = private.into();
        let services = Arc::clone(&self.services);
        let reply = gtk::gio::spawn_blocking(move || {
            services
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .request(action.to_string().as_bytes())
        })
        .await
        .map_err(|_| INTERRUPTED.to_owned())?;
        if reply["doubt"].is_string() {
            self.again.set(true);
        }
        match reply["error"].as_str() {
            Some(message) => Err(message.to_owned()),
            None => Ok(reply),
        }
    }

    /// The server and how to reach it: a typed token, or the trusted private network.
    async fn access(&self) -> Access {
        let server = server_origin(&self.server.text());
        if self.server.text() != server {
            self.server.set_text(&server);
        }
        let token = self.token.text().trim().to_owned();
        let ip = if token.is_empty() {
            self.trusted_ip(&server).await
        } else {
            None
        };
        Access { server, token, ip }
    }

    /// The private address of the server, if it has one.
    async fn trusted_ip(&self, server: &str) -> Option<std::net::Ipv4Addr> {
        let saved = self.config_dir.as_deref().and_then(ScribeRoute::load);
        let route = saved
            .filter(|route| route.server == server)
            .unwrap_or_else(|| ScribeRoute {
                server: server.to_owned(),
                ip: String::new(),
            });
        gtk::gio::spawn_blocking(move || route.trusted_ip())
            .await
            .unwrap_or_default()
    }
}

impl Access {
    fn action(&self, name: &str, mut fields: Value) -> Value {
        fields["action"] = name.into();
        fields["server"] = self.server.clone().into();
        fields["token"] = self.token.clone().into();
        if let Some(ip) = self.ip {
            fields["trusted_ip"] = ip.to_string().into();
        }
        fields
    }

    fn remember(&self, directory: Option<&Path>) {
        let route = ScribeRoute {
            server: self.server.clone(),
            ip: self.ip.map(|ip| ip.to_string()).unwrap_or_default(),
        };
        if let Some(directory) = directory
            && let Err(error) = route.save(directory)
        {
            eprintln!("Could not remember the Scribe server: {error}");
        }
    }
}

/// Why the video at `page` is not sent: a private session is on, or left it playing.
fn kept_from_scribe(state: &PlayerState, page: &str) -> Option<&'static str> {
    if state.private_session {
        Some("Nothing is sent to Scribe in a private session")
    } else if names_nothing(state) && current_youtube_page(state).as_deref() == Some(page) {
        Some("This video is from a private session. Open it again to send it to Scribe.")
    } else {
        None
    }
}

fn is_private(state: &Rc<RefCell<PlayerState>>) -> bool {
    state.borrow().private_session
}

/// A YouTube video that can go to Scribe, playing or not.
pub(crate) struct ScribeVideo {
    pub(crate) page: String,
    pub(crate) title: String,
    pub(crate) duration: Option<f64>,
}

/// Send to Scribe… for the playing YouTube video.
pub(crate) fn open_scribe_send(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    send_playing_video(parent, state, status_toast, true);
}

fn send_playing_video(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    window: bool,
) {
    let page = current_youtube_page(&state.borrow());
    let Some(page) = page else {
        status_toast.show("Open a YouTube video first");
        return;
    };
    let video = {
        let player = state.borrow();
        ScribeVideo {
            page,
            title: current_media_title(&player),
            duration: player
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_playback_state().duration),
        }
    };
    send_video_to_scribe(parent, state, status_toast, video, window);
}

/// Send one video. A server that took audio from this network before gets it at once; the
/// first time a window asks for the server. Later it opens only if `window` is set. A video that was sent shows its own window again.
pub(crate) fn send_video_to_scribe(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    video: ScribeVideo,
    window: bool,
) {
    let ScribeVideo {
        page,
        title,
        duration,
    } = video;
    let existing = state.borrow().scribe_send.dialog(&page);
    if let Some(dialog) = existing {
        dialog.window.present();
        return;
    }
    if let Some(reason) = kept_from_scribe(&state.borrow(), &page) {
        status_toast.show(reason);
        return;
    }

    let Some(duration) = duration.filter(|duration| duration.is_finite() && *duration > 0.0) else {
        status_toast.show("This video is still opening. Try again in a moment.");
        return;
    };

    let (tools, config_dir) = {
        let player = state.borrow();
        let tools = TranscriptionAudioTools {
            direct: TranscriptionAudioTools::guest(),
            yt_dlp: player
                .url_resolver
                .discover()
                .or_else(|| find_executable(youtube_open::YOUTUBE_RESOLVER)),
            js_runtime: player.url_resolver.js_runtime_args(),
            youtube_cookies: player.settings.youtube_external_cookies(),
        };
        let config_dir = player
            .settings
            .path()
            .parent()
            .filter(|directory| !directory.as_os_str().is_empty())
            .map(Path::to_path_buf);
        (tools, config_dir)
    };
    let audio = Box::new(move |page: &str, staging: &Path, cancel: &AtomicBool| {
        tools.fetch(page, staging, cancel)
    });
    let Some(mut services) = SubtitleServices::for_youtube(&page, &title, audio) else {
        status_toast.show("Only a public YouTube video can be sent to Scribe");
        return;
    };
    if let Some(directory) = &config_dir {
        services.remember_in(directory);
    }

    // Without a token only a remembered private address lets the player in.
    let ready = config_dir
        .as_deref()
        .and_then(ScribeRoute::load)
        .is_some_and(|route| route.trusts_this_network());
    let dialog = build(parent, page, &title, duration, services, config_dir);
    show(&dialog, state, status_toast, window || !ready);
    if ready {
        dialog.send.emit_clicked();
    }
}

fn show(
    dialog: &Rc<ScribeSendDialog>,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    present: bool,
) {
    state
        .borrow_mut()
        .scribe_send
        .dialogs
        .push(Rc::clone(dialog));
    connect(dialog, state, status_toast);
    dialog.sync();
    if !present {
        return;
    }
    dialog.window.present();
    if dialog.server.text().is_empty() {
        dialog.server.grab_focus();
        let (dialog, state) = (Rc::clone(dialog), Rc::clone(state));
        glib::spawn_future_local(async move {
            let media_server = jellyfin_view::LibrarySurface::saved_session_server();
            dialog.find_server(&state, media_server).await;
        });
    } else {
        dialog.send.grab_focus();
    }
}

fn info_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-info-label");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_max_width_chars(58);
    label
}

fn build(
    parent: &gtk::ApplicationWindow,
    page: String,
    title: &str,
    duration: f64,
    services: SubtitleServices,
    config_dir: Option<PathBuf>,
) -> Rc<ScribeSendDialog> {
    let window = gtk::Window::builder()
        .title("Send to Scribe")
        .transient_for(parent)
        .destroy_with_parent(true)
        .modal(false)
        .resizable(false)
        .build();
    // Before 4.18, GTK leaves a window destroyed with its parent pointing at that parent. A
    // running request keeps this window longer, and freeing it then reads the freed parent.
    let orphan = window.downgrade();
    parent.connect_destroy(move |_| {
        if let Some(window) = orphan.upgrade() {
            window.set_transient_for(gtk::Window::NONE);
        }
    });
    window_frame::command(&window);
    window.add_css_class("okp-clip-export-dialog");

    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(14);
    content.set_margin_end(14);
    content.set_margin_bottom(14);
    content.set_margin_start(14);
    content.set_width_request(460);
    window.set_child(Some(&content));

    content.append(&command_dialog_title("Send to Scribe"));
    let video = gtk::Label::new(Some(&format!(
        "{title} · {}",
        time_code::format_clock(duration)
    )));
    video.set_xalign(0.0);
    video.set_ellipsize(pango::EllipsizeMode::End);
    video.set_max_width_chars(58);
    video.set_tooltip_text(Some(title));
    content.append(&video);
    content.append(&info_label(PRIVACY));

    let saved = config_dir.as_deref().and_then(ScribeRoute::load);
    let connection = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let server = gtk::Entry::new();
    server.set_placeholder_text(Some("scribe.example.org"));
    server.set_activates_default(true);
    server.set_input_purpose(gtk::InputPurpose::Url);
    let server_label = info_label("Scribe server");
    server_label.set_mnemonic_widget(Some(&server));
    connection.append(&server_label);
    connection.append(&server);
    let token = gtk::PasswordEntry::new();
    token.set_show_peek_icon(true);
    token.set_activates_default(true);
    let token_label = info_label("Access token (not needed on a network your Scribe trusts)");
    token_label.set_mnemonic_widget(Some(&token));
    connection.append(&token_label);
    connection.append(&token);
    let checked = info_label("");
    connection.append(&checked);
    if let Some(route) = saved {
        server.set_text(&route.server);
    }
    content.append(&connection);

    let progress_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let spinner = gtk::Spinner::new();
    spinner.start();
    let progress = info_label("");
    progress_box.append(&spinner);
    progress_box.append(&progress);
    content.append(&progress_box);

    let banner = gtk::Box::new(gtk::Orientation::Vertical, 2);
    banner.add_css_class("okp-clip-export-banner");
    let banner_title = gtk::Label::new(None);
    banner_title.add_css_class("okp-clip-export-banner-title");
    banner_title.set_xalign(0.0);
    banner_title.set_wrap(true);
    let banner_detail = info_label("");
    banner.append(&banner_title);
    banner.append(&banner_detail);
    banner.set_visible(false);
    content.append(&banner);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_margin_top(4);
    let close = gtk::Button::with_label("Close");
    let stop = gtk::Button::with_label("Cancel Sending");
    let load = gtk::Button::with_label("Load Subtitles");
    let queue = gtk::Button::with_label("Open Scribe Queue");
    let open = gtk::Button::with_label("Open in Scribe");
    let forget = gtk::Button::with_label("Forget");
    forget.set_tooltip_text(Some(
        "Remove this video and its transcript from this computer. Scribe keeps its own.",
    ));
    let send = gtk::Button::with_label("Send");
    for button in [&open, &send] {
        button.add_css_class("suggested-action");
    }
    for button in [&close, &stop, &forget, &load, &queue, &open, &send] {
        buttons.append(button);
    }
    content.append(&buttons);
    window.set_default_widget(Some(&send));
    let closing = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(window) = closing.upgrade() {
            window.close();
        }
    });

    let cancel = services.cancel_flag();
    Rc::new(ScribeSendDialog {
        window,
        page,
        title: title.to_owned(),
        duration,
        services: Arc::new(Mutex::new(services)),
        cancel,
        canceled: Cell::new(false),
        shut: Cell::new(false),
        again: Cell::new(false),
        attempt: Cell::new(0),
        text: RefCell::default(),
        config_dir,
        connection,
        server,
        token,
        checked,
        check: Cell::new(0),
        progress_box,
        progress,
        banner,
        banner_title,
        banner_detail,
        open,
        queue,
        load,
        stop,
        forget,
        send,
        sending: Cell::new(false),
        watching: Cell::new(false),
        link: RefCell::new(None),
        origin: RefCell::default(),
        transcript: Cell::new(None),
    })
}

fn connect(
    dialog: &Rc<ScribeSendDialog>,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    let changed = Rc::downgrade(dialog);
    let check_state = Rc::downgrade(state);
    dialog.server.connect_changed(move |_| {
        let (Some(dialog), Some(state)) = (changed.upgrade(), check_state.upgrade()) else {
            return;
        };
        // What was said about the other server says nothing about this one.
        if !dialog.busy()
            && dialog.again.get()
            && server_origin(&dialog.server.text()) != *dialog.origin.borrow()
        {
            dialog.reset();
        }
        dialog.sync();
        glib::spawn_future_local(async move { dialog.check_server(&state).await });
    });

    let typing = Rc::downgrade(dialog);
    dialog.token.connect_changed(move |_| {
        // Another token may open what the last one did not. That is no new sending.
        if let Some(dialog) = typing.upgrade()
            && dialog.again.get()
            && dialog.link.borrow().is_some()
            && !dialog.busy()
        {
            dialog.reset();
        }
    });

    let sender = Rc::downgrade(dialog);
    let send_state = Rc::downgrade(state);
    let send_toast = Rc::clone(status_toast);
    dialog.send.connect_clicked(move |_| {
        let (Some(dialog), Some(state)) = (sender.upgrade(), send_state.upgrade()) else {
            return;
        };
        if dialog.busy() {
            return;
        }
        dialog.canceled.set(false);
        // A job that Scribe gave up on is no reason to ask first.
        let again = dialog.again.get();
        let attempt = dialog.begin();
        dialog.sending.set(true);
        dialog.banner.set_visible(false);
        dialog.step("Checking the video…");
        let toast = Rc::clone(&send_toast);
        glib::spawn_future_local(async move {
            let result = send(&dialog, &state, again).await;
            if dialog.attempt.get() != attempt {
                return;
            }
            let canceled = dialog.canceled.get();
            dialog.sending.set(false);
            dialog.watching.set(false);
            let doubt = dialog.again.get();
            if let Err(Problem { title, message }) = result {
                if doubt {
                    let title = if title == NOT_SENT { MAY_HAVE } else { title };
                    dialog.notice("warning", title, &message);
                } else if canceled {
                    dialog.notice("warning", "Not sent", "Sending to Scribe was canceled.");
                } else {
                    dialog.notice("danger", title, &message);
                }
            }
            // A doubt is told also after a cancel: the next press must not come as a surprise.
            if !dialog.window.is_visible() && (doubt || !canceled) {
                toast.show(&format!("{}: {}", dialog.banner_title.text(), dialog.title));
            }
        });
    });

    let stopping = Rc::downgrade(dialog);
    dialog.stop.connect_clicked(move |_| {
        if let Some(dialog) = stopping.upgrade() {
            dialog.cancel_sending();
            dialog.step("Canceling…");
        }
    });

    let forgetting = Rc::downgrade(dialog);
    let forget_state = Rc::downgrade(state);
    dialog.forget.connect_clicked(move |button| {
        let (Some(dialog), Some(state)) = (forgetting.upgrade(), forget_state.upgrade()) else {
            return;
        };
        button.set_sensitive(false);
        glib::spawn_future_local(async move {
            let done = match dialog.config_dir.as_deref() {
                Some(directory) => jobs::forget(&state, directory, &dialog.page).await,
                None => Ok(()),
            };
            dialog.forget.set_sensitive(true);
            if let Err(message) = done {
                dialog.notice("danger", "Not removed", &message);
                return;
            }
            dialog.begin();
            dialog.watching.set(false);
            dialog.notice(
                "accent",
                "Forgotten on this computer",
                "What Scribe has stays there. Sending this video again may cost money again.",
            );
        });
    });

    let opening = Rc::downgrade(dialog);
    dialog.open.connect_clicked(move |_| {
        let link = opening
            .upgrade()
            .and_then(|dialog| dialog.link.borrow().clone());
        if let Some(link) = link {
            open_external_http_url(&link);
        }
    });

    let queueing = Rc::downgrade(dialog);
    dialog.queue.connect_clicked(move |_| {
        if let Some(dialog) = queueing.upgrade() {
            open_external_http_url(&dialog.origin.borrow());
        }
    });

    let loading = Rc::downgrade(dialog);
    let load_state = Rc::downgrade(state);
    let load_toast = Rc::clone(status_toast);
    dialog.load.connect_clicked(move |button| {
        let (Some(dialog), Some(state)) = (loading.upgrade(), load_state.upgrade()) else {
            return;
        };
        button.set_sensitive(false);
        let toast = Rc::clone(&load_toast);
        glib::spawn_future_local(async move {
            match load_subtitles(&dialog, &state).await {
                Ok(()) => dialog.notice("accent", "Subtitles added to this playback", ""),
                Err(message) => dialog.notice("danger", "Subtitles were not added", &message),
            }
            dialog.load.set_sensitive(true);
            if !dialog.window.is_visible() {
                let (title, detail) = (dialog.banner_title.text(), dialog.banner_detail.text());
                toast.show(&if detail.is_empty() {
                    title.to_string()
                } else {
                    format!("{title}: {detail}")
                });
            }
        });
    });

    let closing = Rc::downgrade(dialog);
    let close_state = Rc::downgrade(state);
    dialog.window.connect_close_request(move |window| {
        let (Some(dialog), Some(state)) = (closing.upgrade(), close_state.upgrade()) else {
            return glib::Propagation::Proceed;
        };
        if dialog.busy() || dialog.link.borrow().is_some() || dialog.again.get() {
            // The work goes on and a toast tells how it ended; a finished one can be reopened. The
            // button over the video goes on telling a doubt.
            window.set_visible(false);
        } else {
            close(&state, &dialog);
        }
        glib::Propagation::Stop
    });

    let destroyed = Rc::downgrade(dialog);
    dialog.window.connect_destroy(move |_| {
        if let Some(dialog) = destroyed.upgrade() {
            dialog.shut();
        }
    });

    let keys = gtk::EventControllerKey::new();
    let escape = dialog.window.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape
            && let Some(window) = escape.upgrade()
        {
            window.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    dialog.window.add_controller(keys);
}

fn close(state: &Rc<RefCell<PlayerState>>, dialog: &Rc<ScribeSendDialog>) {
    state
        .borrow_mut()
        .scribe_send
        .dialogs
        .retain(|open| !Rc::ptr_eq(open, dialog));
    dialog.window.destroy();
}

/// Fetch the audio, upload it and follow the job until Scribe has the transcript.
async fn send(
    dialog: &ScribeSendDialog,
    state: &Rc<RefCell<PlayerState>>,
    again: bool,
) -> Result<(), Problem> {
    let access = dialog.access().await;
    dialog.origin.replace(access.server.clone());
    dialog.check_canceled()?;
    let ready = dialog
        .request(
            is_private(state),
            access.action(
                "prepare",
                json!({"start": "0", "end": "0", "duration": dialog.duration, "again": again}),
            ),
        )
        .await?;
    // Preparing clears the core's cancel flag, so a Cancel up to here counts only now.
    dialog.check_canceled()?;
    let doubt = ready["doubt"].as_str();
    if matches!(doubt, Some("silent" | "missing")) {
        // The player goes on asking. The window shows the doubt until the text is here.
        let (origin, id) = (access.server.clone(), ready["job"].as_u64().unwrap_or(0));
        state.borrow_mut().scribe_send.jobs.follow_with(&access);
        dialog.again.set(false);
        dialog.sending.set(false);
        dialog.watching.set(true);
        dialog.link.replace(Some(format!("{origin}/#/jobs/{id}")));
        dialog.open.set_label(&format!("Open Job #{id}"));
        return watch(dialog, state, origin, id).await;
    }
    if let Some(doubt) = doubt {
        // The core has said what is known. Only a press on Send Again goes past it.
        return Err(Problem {
            title: if doubt == "failed" {
                "There was no transcript the last time"
            } else {
                MAY_HAVE
            },
            message: ready["message"].as_str().unwrap_or_default().to_owned(),
        });
    }
    if let Some(id) = ready["known"].as_u64() {
        state.borrow_mut().scribe_send.jobs.follow_with(&access);
        // Sent before, perhaps by an earlier run. It is not paid for a second time.
        dialog.sending.set(false);
        dialog.watching.set(true);
        let origin = access.server.clone();
        dialog.origin.replace(origin.clone());
        dialog.link.replace(Some(format!("{origin}/#/jobs/{id}")));
        dialog.open.set_label(&format!("Open Job #{id}"));
        dialog.notice(
            "accent",
            "Scribe already has this video",
            &format!(
                "Nothing is sent again. {}",
                how_it_comes(ready["lasting"] == true)
            ),
        );
        return watch(dialog, state, origin, id).await;
    }
    let origin = ready["origin"].as_str().unwrap_or_default().to_owned();

    dialog.step("Fetching the audio of this video…");
    dialog
        .request(is_private(state), json!({"action": "extract"}))
        .await?;

    dialog.step("Sending the audio to Scribe…");
    let job = dialog
        .request(
            is_private(state),
            access.action("upload", json!({"audio": ""})),
        )
        .await?;
    access.remember(dialog.config_dir.as_deref());
    let remembered = job["remembered"] == true;
    if remembered {
        let jobs = &mut state.borrow_mut().scribe_send.jobs;
        jobs.follow_with(&access);
        jobs.renew();
    }

    // From here Scribe owns the audio: closing the player does not stop the job.
    dialog.sending.set(false);
    dialog.watching.set(true);
    let id = job["job"].as_u64().unwrap_or_default();
    dialog.origin.replace(origin.clone());
    dialog.link.replace(Some(format!("{origin}/#/jobs/{id}")));
    dialog.open.set_label(&format!("Open Job #{id}"));
    // The core keeps a job whose Cancel came after the whole upload.
    let late = dialog.canceled.replace(false);
    dialog.notice(
        "accent",
        if late {
            "Scribe already has this video"
        } else {
            "Sent to Scribe"
        },
        if remembered {
            how_it_comes(job["lasting"] == true)
        } else {
            "You can close this window. Scribe keeps working and the transcript appears in its library. To add it to this video, keep the player open and press Load Subtitles here when it is ready."
        },
    );
    if remembered {
        watch(dialog, state, origin, id).await
    } else {
        follow(dialog, state, &access, origin, id, job).await
    }
}

/// Show what the core knows of a remembered job until it has ended. The player asks Scribe about
/// it in the background; this only looks.
async fn watch(
    dialog: &ScribeSendDialog,
    state: &Rc<RefCell<PlayerState>>,
    origin: String,
    id: u64,
) -> Result<(), Problem> {
    let Some(directory) = dialog.config_dir.as_deref() else {
        return Ok(());
    };
    let attempt = dialog.attempt.get();
    loop {
        dialog.step(&format!("Scribe job {id}: transcribing…"));
        let job = jobs::look(state, directory, &dialog.page, &origin).await;
        if dialog.shut.get() || dialog.attempt.get() != attempt {
            return Ok(());
        }
        if let Some(reason) = jobs::denied(state, &origin) {
            dialog.link.replace(None);
            dialog.again.set(false);
            return Err(Problem {
                title: "Scribe denied access",
                message: format!(
                    "{reason} Then press Send: Scribe has this video already, so nothing is sent again."
                ),
            });
        }
        match job["state"].as_str() {
            // A private session gets no answer. The job is looked at again when it ends.
            _ if job["error"].is_string() => (),
            Some("ready") => {
                dialog.again.set(false);
                let transcript = job["transcript"].as_u64();
                if let Some(transcript) = transcript {
                    dialog
                        .link
                        .replace(Some(format!("{origin}/#/transcript/{transcript}")));
                    dialog.open.set_label("Open Transcript");
                }
                dialog.transcript.set(transcript.or(Some(id)));
                dialog.text.replace(job["path"].as_str().map(PathBuf::from));
                dialog.watching.set(false);
                dialog.notice("accent", "The transcript is ready", "");
                return Ok(());
            }
            Some("failed") => {
                // The core says why, and what another sending may cost.
                dialog.again.set(true);
                return Err(Problem {
                    title: "There is no transcript of this video",
                    message: job["message"].as_str().unwrap_or_default().to_owned(),
                });
            }
            Some(_) if job["doubt"].is_string() => {
                if !dialog.again.replace(true) {
                    dialog.watching.set(false);
                    let message = job["message"].as_str().unwrap_or_default();
                    dialog.notice("warning", MAY_HAVE, message);
                }
            }
            Some(_) => {
                if dialog.again.replace(false) {
                    dialog.watching.set(true);
                    dialog.notice("accent", "Scribe is working on this video", "");
                }
            }
            // The history was cleared.
            None => {
                dialog.begin();
                dialog.watching.set(false);
                dialog.notice(
                    "accent",
                    "Forgotten on this computer",
                    "What Scribe has stays there.",
                );
                return Ok(());
            }
        }
        glib::timeout_future(WATCH).await;
    }
}

/// Follow an accepted job that the player does not remember until Scribe has the transcript.
async fn follow(
    dialog: &ScribeSendDialog,
    state: &Rc<RefCell<PlayerState>>,
    access: &Access,
    origin: String,
    id: u64,
    mut job: Value,
) -> Result<(), Problem> {
    let attempt = dialog.attempt.get();
    let unfinished = |message: String| Problem {
        title: "Scribe did not finish this video",
        message,
    };
    for _ in 0..JOB_POLLS {
        let status = job["status"].as_str().unwrap_or_default();
        if status == "failed" {
            dialog.again.set(true);
            return Err(unfinished(format!(
                "Scribe job {id} failed. Check it in Scribe. Sending it again may cost money again."
            )));
        }
        if let Some(transcript) = job["transcript"].as_u64() {
            dialog
                .link
                .replace(Some(format!("{origin}/#/transcript/{transcript}")));
            dialog.open.set_label("Open Transcript");
            dialog.transcript.set(Some(transcript));
            dialog.watching.set(false);
            dialog.notice("accent", "The transcript is ready", "");
            return Ok(());
        }
        if status == "done" {
            dialog.again.set(true);
            return Err(unfinished(format!(
                "Scribe job {id} ended without a transcript. Sending it again may cost money again."
            )));
        }
        dialog.step(&format!("Scribe job {id}: {status}…"));
        glib::timeout_future(JOB_POLL).await;
        // A private session asks nothing; the job is followed again when it ends.
        while is_private(state) && !dialog.shut.get() {
            glib::timeout_future(PRIVATE_POLL).await;
        }
        let forgotten = || dialog.attempt.get() != attempt;
        if dialog.shut.get() || forgotten() {
            return Ok(());
        }
        // A dropped connection does not end the job; ask again on the next turn.
        if let Ok(next) = dialog
            .request(false, access.action("job", json!({"id": id})))
            .await
        {
            job = next;
        }
        if forgotten() {
            return Ok(());
        }
    }
    Ok(())
}

/// Add the timed transcript to the video it was made for, for this playback only.
async fn load_subtitles(
    dialog: &ScribeSendDialog,
    state: &Rc<RefCell<PlayerState>>,
) -> Result<(), String> {
    const CHANGED: &str = "Playback changed. Open this video again to use its subtitles.";
    const FAILED: &str = "Could not prepare the subtitle file.";
    let current = || current_youtube_page(&state.borrow()).as_ref() == Some(&dialog.page);
    if !current() {
        return Err(CHANGED.to_owned());
    }
    let text = dialog.text.borrow().clone();
    if jobs::has_text(&state.borrow(), text.as_deref()) {
        return Ok(());
    }
    if let Some(text) = text {
        if !jobs::add(state, text) {
            return Err("The player could not add the subtitles. Try again.".to_owned());
        }
        return Ok(());
    }
    let transcript = dialog.transcript.get().ok_or(INTERRUPTED)?;
    let access = dialog.access().await;
    dialog
        .request(
            is_private(state),
            access.action("fetch", json!({"reference": transcript.to_string()})),
        )
        .await?;
    let saved = dialog
        .request(is_private(state), json!({"action": "save"}))
        .await?;
    let mut file = tempfile::Builder::new()
        .prefix("Scribe-")
        .suffix(".srt")
        .tempfile()
        .map_err(|_| FAILED)?;
    std::io::Write::write_all(
        &mut file,
        saved["srt"].as_str().unwrap_or_default().as_bytes(),
    )
    .map_err(|_| FAILED)?;
    let path = file.into_temp_path();
    if !current() {
        return Err(CHANGED.to_owned());
    }
    if !load_subtitle_import(
        state,
        subtitle_import::ExternalSubtitleImport::scribe(path.to_path_buf()),
    ) {
        // The player keeps a refused file for later, and this one is about to go.
        state
            .borrow_mut()
            .pending_subtitles
            .retain(|pending| pending.path().as_os_str() != path.as_os_str());
        return Err("The player could not add the subtitles. Try again.".to_owned());
    }
    state.borrow_mut().scribe_send.subtitles.push(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{on_gtk_thread, test_application};

    fn playing(url: &str) -> Rc<RefCell<PlayerState>> {
        Rc::new(RefCell::new(PlayerState {
            current_url: Some(url.to_owned()),
            ..PlayerState::default()
        }))
    }

    #[test]
    fn a_video_that_a_private_session_left_playing_is_not_sent() {
        const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let state = playing(PAGE);
        let mut state = state.borrow_mut();
        assert_eq!(kept_from_scribe(&state, PAGE), None);
        set_private_session(&mut state, true);
        let during = kept_from_scribe(&state, PAGE);
        assert!(during.unwrap().contains("in a private session"));
        chosen_in_private(&mut state);
        set_private_session(&mut state, false);
        let after = kept_from_scribe(&state, PAGE);
        assert!(after.unwrap().contains("Open it again"), "{after:?}");
        // One on the YouTube page is not what plays.
        let other = "https://www.youtube.com/watch?v=aaaaaaaaaaa";
        assert_eq!(kept_from_scribe(&state, other), None);
    }

    #[test]
    fn only_a_single_youtube_video_has_a_page_to_send() {
        let page = |url: &str| current_youtube_page(&playing(url).borrow());
        assert_eq!(
            page("https://youtu.be/dQw4w9WgXcQ?si=shared").as_deref(),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        assert_eq!(page("https://www.youtube.com/playlist?list=PL0123"), None);
        assert_eq!(page("https://example.org/film.mp4"), None);
        assert_eq!(current_youtube_page(&PlayerState::default()), None);
    }

    /// The Subtitles rows for `state`, as the popover appends them.
    fn scribe_row(
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
    ) -> gtk::Button {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::new();
        let toast = Rc::new(StatusToast::new());
        append_scribe_subtitle_rows(&content, &popover, parent, state, &toast);
        content
            .first_child()
            .and_downcast::<gtk::Button>()
            .expect("the Scribe row")
    }

    /// A window for the playing video whose audio comes from `audio`, not from YouTube.
    fn open_window(
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        server: &str,
        audio: okp_core::subtitle_services::TranscriptionAudio,
    ) -> Rc<ScribeSendDialog> {
        let page = current_youtube_page(&state.borrow()).unwrap();
        let services = SubtitleServices::for_youtube(&page, "A talk", audio).unwrap();
        let dialog = build(parent, page, "A talk", 19.0, services, None);
        show(&dialog, state, &Rc::new(StatusToast::new()), true);
        dialog.server.set_text(server);
        // A token skips the name lookup; preparing an upload is offline.
        dialog.token.set_text("fixture");
        dialog
    }

    fn run_until(done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "the send did not settle");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_subtitles_row_opens_one_window_and_a_private_session_stops_it() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");

            let row = scribe_row(&parent, &state);
            assert!(row.is_sensitive());
            row.emit_clicked();
            assert!(
                state.borrow().scribe_send.dialogs.is_empty(),
                "the length of the video is not known yet"
            );
            let dialog = open_window(&parent, &state, "", Box::new(|_, _, _| Err("unused")));
            row.emit_clicked();
            let again = state
                .borrow()
                .scribe_send
                .dialogs
                .first()
                .cloned()
                .expect("window");
            assert!(Rc::ptr_eq(&dialog, &again));

            // Closing the window while the audio is on the way keeps the work.
            dialog.sending.set(true);
            dialog.window.close();
            assert!(!state.borrow().scribe_send.dialogs.is_empty());
            assert!(!dialog.cancel.load(Ordering::Acquire));

            set_private_session(&mut state.borrow_mut(), true);
            assert!(dialog.cancel.load(Ordering::Acquire));
            assert!(!scribe_row(&parent, &state).is_sensitive());

            dialog.sending.set(false);
            dialog.window.close();
            assert!(state.borrow().scribe_send.dialogs.is_empty());
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn shutdown_waits_for_the_scribe_request_before_discarding_its_plan() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/abcdefghijk");
            let fetched = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&fetched);
            let dialog = open_window(
                &parent,
                &state,
                "",
                Box::new(move |_, _, _| {
                    seen.store(true, Ordering::Release);
                    Err("unused")
                }),
            );
            let mut request = dialog.services.lock().unwrap();
            let prepared = request.request(
                br#"{"action":"prepare","youtube":true,
                "private":false,"server":"https://scribe.example.invalid","token":"fixture",
                "start":"0","end":"0","duration":19.0}"#,
            );
            assert_eq!(prepared["origin"], "https://scribe.example.invalid");

            // The in-flight request owns this lock until it releases its audio.
            let worker = shutdown_scribe_send(&state).expect("Scribe cleanup worker");
            assert!(dialog.shut.get());
            assert!(dialog.cancel.load(Ordering::Acquire));
            let finished = Rc::new(Cell::new(false));
            let observed = Rc::clone(&finished);
            // Its own limit, which a busy computer does not reach: the order is what counts.
            let limit = Duration::from_secs(60);
            finish_after(&app, Some(worker), limit, move || observed.set(true));
            let elapsed = Rc::new(Cell::new(false));
            let observed = Rc::clone(&elapsed);
            glib::timeout_add_local_once(Duration::from_millis(100), move || observed.set(true));
            run_until(|| elapsed.get());
            assert!(
                !finished.get(),
                "quit ran before the request released its work"
            );

            drop(request);
            run_until(|| finished.get());
            dialog.cancel.store(false, Ordering::Release);
            let reply = dialog
                .services
                .lock()
                .unwrap()
                .request(br#"{"action":"extract","youtube":true,"private":false}"#);
            assert!(
                reply["error"].is_string(),
                "the pending upload was not discarded"
            );
            assert!(!fetched.load(Ordering::Acquire));
            dialog.window.destroy();
            parent.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_window_kept_by_a_request_lets_go_of_the_closed_player() {
        on_gtk_thread(|| {
            let parent = gtk::ApplicationWindow::builder().build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let dialog = open_window(&parent, &state, "", Box::new(|_, _, _| Err("unused")));
            assert!(dialog.window.transient_for().is_some());

            // Looked at while the parent is still valid: later the pointer may dangle.
            let released = Rc::new(Cell::new(None));
            let (seen, window) = (Rc::clone(&released), dialog.window.clone());
            parent.connect_destroy(move |_| seen.set(Some(window.transient_for().is_none())));
            let gone = parent.downgrade();
            parent.destroy();
            drop(parent);
            assert!(gone.upgrade().is_none(), "the player window is freed");
            assert_eq!(released.get(), Some(true));
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_cancel_while_the_video_is_checked_never_reaches_the_audio() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let fetched = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&fetched);
            let dialog = open_window(
                &parent,
                &state,
                "https://scribe.invalid",
                Box::new(move |_, _, _| {
                    seen.store(true, Ordering::Release);
                    Err("fetched")
                }),
            );

            let stops: [&dyn Fn(); 2] = [&|| dialog.stop.emit_clicked(), &|| {
                set_private_session(&mut state.borrow_mut(), true);
                set_private_session(&mut state.borrow_mut(), false);
            }];
            for stop in stops {
                dialog.send.emit_clicked();
                assert!(dialog.stop.is_visible());
                stop();
                run_until(|| !dialog.sending.get());
                assert!(!fetched.load(Ordering::Acquire));
                assert_eq!(dialog.banner_title.text(), "Not sent");
            }

            // A cancel that arrives while the core prepares, just before it clears its flag.
            dialog.canceled.set(false);
            let mut sending = Box::pin(send(&dialog, &state, false));
            let held = dialog.services.lock().unwrap();
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(sending.as_mut().poll(&mut context).is_pending());
            dialog.cancel_sending();
            drop(held);
            let result = glib::MainContext::default().block_on(sending);
            assert_eq!(result, Err(CANCELED.to_owned().into()));
            assert!(!fetched.load(Ordering::Acquire));

            // The next attempt starts clean: its own error, not the old cancel.
            dialog.server.set_text("http://scribe.invalid");
            dialog.send.emit_clicked();
            run_until(|| !dialog.sending.get());
            assert_eq!(dialog.banner_title.text(), "This video was not sent");
            assert!(dialog.banner_detail.text().contains("HTTPS origin"));

            dialog.server.set_text("https://scribe.invalid");
            dialog.send.emit_clicked();
            run_until(|| !dialog.sending.get());
            assert!(fetched.load(Ordering::Acquire));
            dialog.window.close();
            parent.close();
        });
    }

    fn labels(widget: &gtk::Widget) -> Vec<String> {
        let mut found = Vec::new();
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(labels(&widget));
            child = widget.next_sibling();
        }
        found
    }

    /// Press the row with this text in the button's menu.
    fn press_row(popover: &gtk::Popover, text: &str) {
        fn find(widget: &gtk::Widget, text: &str) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && labels(widget).iter().any(|label| label == text)
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(found) = find(&widget, text) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(popover.upcast_ref(), text)
            .unwrap_or_else(|| panic!("no row {text}"))
            .emit_clicked();
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_found_server_fills_only_an_empty_field_and_sends_nothing() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let dialog = open_window(&parent, &state, "", Box::new(|_, _, _| Err("unused")));
            let found = "https://scribe.invalid";
            for refused in [Ok(ServerAnswer::WantsToken), Err("silent")] {
                dialog.offer_server(found, refused);
                assert_eq!(dialog.server.text(), "");
            }
            dialog.offer_server(found, Ok(ServerAnswer::Trusted));
            assert_eq!(dialog.server.text(), found);
            assert!(dialog.send.is_sensitive() && !dialog.sending.get());

            dialog.server.set_text("typed.example.org");
            dialog.offer_server(found, Ok(ServerAnswer::Trusted));
            assert_eq!(dialog.server.text(), "typed.example.org");
            dialog.window.destroy();
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_lost_answer_is_told_and_only_send_again_or_forget_gets_past_it() {
        const SERVER: &str = "https://scribe.invalid";
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let page = current_youtube_page(&state.borrow()).unwrap();
            let folder = tempfile::tempdir().unwrap();
            let sent = okp_core::scribe_jobs::ScribeJobs::new(folder.path());
            // An earlier run began to send this video and never learned what became of it.
            sent.sending(okp_core::scribe_jobs::Upload {
                video: &page,
                server: SERVER,
                title: None,
                ip: None,
            })
            .unwrap();
            let fetched = Arc::new(AtomicBool::new(false));
            let fetch = Arc::clone(&fetched);
            let audio = Box::new(move |_: &str, _: &Path, _: &AtomicBool| {
                fetch.store(true, Ordering::Release);
                Err("no sound in this test")
            });
            let mut services = SubtitleServices::for_youtube(&page, "A talk", audio).unwrap();
            services.remember_in(folder.path());
            let directory = Some(folder.path().to_owned());
            let dialog = build(&parent, page.clone(), "A talk", 19.0, services, directory);
            show(&dialog, &state, &Rc::new(StatusToast::new()), true);
            dialog.server.set_text(SERVER);
            dialog.token.set_text("fixture");

            dialog.send.emit_clicked();
            run_until(|| dialog.again.get() && !dialog.busy());
            assert!(
                !fetched.load(Ordering::Acquire),
                "nothing is fetched or sent"
            );
            assert_eq!(dialog.send.label().unwrap(), "Send Again");
            assert!(dialog.forget.get_visible() && dialog.queue.get_visible());

            dialog.send.emit_clicked();
            run_until(|| fetched.load(Ordering::Acquire) && !dialog.busy());
            assert!(
                sent.at(&page, SERVER).is_some(),
                "nothing was sent: the doubt stays"
            );

            dialog.send.emit_clicked();
            run_until(|| dialog.again.get() && !dialog.busy());
            dialog.forget.emit_clicked();
            run_until(|| !dialog.again.get());
            assert_eq!(sent.of(&page), None);
            assert_eq!(dialog.send.label().unwrap(), "Send");
            assert!(!dialog.forget.get_visible());
            dialog.window.destroy();
            parent.close();
        });
    }

    /// A window over a list of sent videos, and whether it fetched a sound.
    fn remembering(
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        folder: &Path,
        server: &str,
    ) -> (Rc<ScribeSendDialog>, Arc<AtomicBool>, Arc<AtomicBool>) {
        let page = current_youtube_page(&state.borrow()).unwrap();
        let (fetched, go_on) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        );
        let (fetch, wait) = (Arc::clone(&fetched), Arc::clone(&go_on));
        let audio = Box::new(move |_: &str, _: &Path, cancel: &AtomicBool| {
            fetch.store(true, Ordering::Release);
            while !wait.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("no sound in this test")
        });
        let mut services = SubtitleServices::for_youtube(&page, "A talk", audio).unwrap();
        services.remember_in(folder);
        let dialog = build(
            parent,
            page,
            "A talk",
            19.0,
            services,
            Some(folder.to_owned()),
        );
        show(&dialog, state, &Rc::new(StatusToast::new()), true);
        dialog.server.set_text(server);
        dialog.token.set_text("fixture");
        (dialog, fetched, go_on)
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_video_that_gave_no_transcript_is_told_before_it_is_paid_for_again() {
        use okp_core::scribe_jobs::{Reason, ScribeJobs};
        const SERVER: &str = "https://scribe.invalid";
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let folder = tempfile::tempdir().unwrap();
            let sent = ScribeJobs::new(folder.path());
            let page = current_youtube_page(&state.borrow()).unwrap();
            sent.sent(&page, SERVER, 5).unwrap();
            let (dialog, fetched, _) = remembering(&parent, &state, folder.path(), SERVER);

            // The window is open while Scribe finds that nobody speaks.
            dialog.send.emit_clicked();
            run_until(|| dialog.watching.get() && dialog.progress.text().contains("job 5"));
            sent.finished(&sent.of(&page).unwrap(), Err(Reason::Silent))
                .unwrap();
            run_until(|| !dialog.busy());
            assert!(dialog.banner_detail.text().contains("no speech"));
            assert!(dialog.banner_detail.text().contains("may cost money again"));
            assert_eq!(dialog.send.label().unwrap(), "Send Again");
            // The button over the video opens the window and sends nothing by itself.
            let button = gtk::Button::new();
            parent.set_child(Some(&button));
            connect_scribe_button(&button, &parent, &state, &Rc::new(StatusToast::new()));
            assert!(labels(button.upcast_ref()).contains(&"Check Scribe".to_owned()));
            button.emit_clicked();
            assert!(!dialog.busy() && !fetched.load(Ordering::Acquire));
            dialog.window.destroy();
            state.borrow_mut().scribe_send.dialogs.clear();

            // Another run of the player.
            let (dialog, _, _) = remembering(&parent, &state, folder.path(), SERVER);
            dialog.send.emit_clicked();
            run_until(|| dialog.again.get() && !dialog.busy());
            assert!(dialog.banner_detail.text().contains("no speech"));
            assert!(
                !fetched.load(Ordering::Acquire),
                "nothing is fetched or sent"
            );
            // The button over the video tells it too, also after a cancel, and sends nothing.
            dialog.canceled.set(true);
            dialog.window.close();
            let button = gtk::Button::new();
            parent.set_child(Some(&button));
            let toast = Rc::new(StatusToast::new());
            connect_scribe_button(&button, &parent, &state, &toast);
            assert!(labels(button.upcast_ref()).contains(&"Check Scribe".to_owned()));
            button.emit_clicked();
            assert!(dialog.window.is_visible() && !dialog.busy() && dialog.again.get());
            // Another server knows nothing of it.
            dialog.server.set_text("https://other.invalid");
            assert_eq!(dialog.send.label().unwrap(), "Send");
            dialog.window.destroy();
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_doubt_during_the_wait_is_shown_and_ends_when_the_text_comes() {
        use okp_core::scribe_jobs::ScribeJobs;
        const SERVER: &str = "https://scribe.invalid";
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let folder = tempfile::tempdir().unwrap();
            let sent = ScribeJobs::new(folder.path());
            let page = current_youtube_page(&state.borrow()).unwrap();
            sent.sent(&page, SERVER, 5).unwrap();
            let (dialog, fetched, _) = remembering(&parent, &state, folder.path(), SERVER);
            dialog.send.emit_clicked();
            run_until(|| dialog.watching.get() && dialog.link.borrow().is_some());

            // Scribe has said after more than a week that it is not done.
            let list = folder.path().join("scribe-jobs.json");
            let mut jobs: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
            jobs[0]["unfinished"] = json!(1);
            std::fs::write(&list, jobs.to_string()).unwrap();
            run_until(|| dialog.again.get());
            assert_eq!(dialog.banner_title.text(), MAY_HAVE);
            assert_eq!(dialog.send.label().unwrap(), "Send Again");
            assert!(dialog.send.get_visible() && !dialog.busy());

            sent.finished(&sent.of(&page).unwrap(), Ok("1\n")).unwrap();
            run_until(|| dialog.transcript.get().is_some());
            assert!(!dialog.again.get() && !dialog.send.get_visible());
            assert_eq!(dialog.banner_title.text(), "The transcript is ready");

            // A cleared history leaves a window that has sent nothing.
            state.borrow_mut().scribe_send.jobs = jobs::Jobs::in_folder(folder.path());
            crate::playback::clear_history_state(&mut state.borrow_mut()).unwrap();
            run_until(|| dialog.banner_title.text().is_empty());
            assert_eq!(dialog.send.label().unwrap(), "Send");
            assert!(dialog.text.borrow().is_none() && !dialog.load.get_visible());
            assert!(!fetched.load(Ordering::Acquire));
            dialog.window.destroy();
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_denied_token_can_be_corrected_and_a_new_attempt_outlives_the_old_one() {
        use okp_core::scribe_jobs::ScribeJobs;
        const SERVER: &str = "https://scribe.invalid";
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let folder = tempfile::tempdir().unwrap();
            let sent = ScribeJobs::new(folder.path());
            let page = current_youtube_page(&state.borrow()).unwrap();
            sent.sent(&page, SERVER, 5).unwrap();
            let (dialog, fetched, go_on) = remembering(&parent, &state, folder.path(), SERVER);
            let watched = || dialog.watching.get() && dialog.link.borrow().is_some();

            dialog.send.emit_clicked();
            run_until(watched);
            assert!(!dialog.connection.get_visible());
            let asked = state.borrow().scribe_send.jobs.tokens.clone();
            jobs::deny(&mut state.borrow_mut(), &asked, SERVER, "Check the token.");
            run_until(|| !dialog.busy());
            assert_eq!(dialog.banner_title.text(), "Scribe denied access");
            assert!(dialog.connection.get_visible() && dialog.send.get_visible());
            assert!(sent.of(&page).is_some(), "the job stays");

            // Forgotten, and sent afresh before the old attempt has noticed.
            dialog.send.emit_clicked();
            run_until(watched);
            dialog.forget.emit_clicked();
            run_until(|| sent.of(&page).is_none() && !dialog.busy());
            go_on.store(false, Ordering::Release);
            dialog.send.emit_clicked();
            run_until(|| fetched.load(Ordering::Acquire));
            let later = Instant::now() + WATCH * 2;
            run_until(|| Instant::now() > later);
            assert!(dialog.sending.get() && dialog.stop.get_visible());
            // So a private session still stops it.
            state.borrow().scribe_send.stop();
            run_until(|| !dialog.busy());
            assert!(dialog.canceled.get());
            dialog.window.destroy();
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn one_press_goes_only_to_a_remembered_server_on_the_private_network() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            for (ip, one_press) in [("192.168.7.7", true), ("", false), ("8.8.8.8", false)] {
                let config = tempfile::tempdir().unwrap();
                let route = ScribeRoute {
                    server: "https://scribe.invalid".to_owned(),
                    ip: ip.to_owned(),
                };
                route.save(config.path()).unwrap();
                let state = Rc::new(RefCell::new(PlayerState {
                    settings: settings::SettingsStore::open_at(config.path().join("settings.json")),
                    ..PlayerState::default()
                }));
                let video = ScribeVideo {
                    page: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
                    title: "A talk".to_owned(),
                    duration: Some(19.0),
                };
                let toast = Rc::new(StatusToast::new());
                send_video_to_scribe(&parent, &state, &toast, video, false);
                let dialog = state.borrow().scribe_send.dialogs[0].clone();
                assert_eq!(dialog.sending.get(), one_press, "{ip:?}");
                assert_eq!(dialog.window.is_visible(), !one_press, "{ip:?}");
                assert_eq!(dialog.server.text(), "https://scribe.invalid");
                // Stopped before the main loop runs: no audio is fetched here.
                dialog.shut();
                run_until(|| !dialog.sending.get());
                dialog.window.destroy();
            }
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_button_over_the_video_sends_cancels_and_offers_the_transcript() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let button = gtk::Button::new();
            parent.set_child(Some(&button));
            parent.present();
            let popover =
                connect_scribe_button(&button, &parent, &state, &Rc::new(StatusToast::new()));
            let says = |text: &str| labels(button.upcast_ref()).contains(&text.to_owned());
            let offers = |text: &str| labels(popover.upcast_ref()).contains(&text.to_owned());
            assert!(button.is_visible() && says("Transcribe"));
            assert!(!button.is_sensitive(), "no length yet, or a live stream");

            let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = Arc::clone(&fetches);
            let dialog = open_window(
                &parent,
                &state,
                "https://scribe.invalid",
                Box::new(move |_, _, cancel| {
                    seen.fetch_add(1, Ordering::AcqRel);
                    while !cancel.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(CANCELED)
                }),
            );
            dialog.send.emit_clicked();
            dialog.window.close();
            // One press after a cancel sends the same video again, without a window.
            for attempt in 1..=2 {
                run_until(|| fetches.load(Ordering::Acquire) == attempt && says("Sending…"));
                if !popover.is_visible() {
                    button.emit_clicked();
                }
                run_until(|| offers("Cancel Sending"));
                press_row(&popover, "Cancel Sending");
                run_until(|| !dialog.sending.get() && says("Transcribe"));
                run_until(|| !popover.is_visible());
                if attempt == 1 {
                    button.emit_clicked();
                    assert!(!dialog.window.is_visible());
                }
            }
            assert_eq!(state.borrow().scribe_send.dialogs.len(), 1);

            // The job is on the server, then its transcript is ready.
            dialog.canceled.set(false);
            dialog.watching.set(true);
            dialog
                .link
                .replace(Some("https://scribe.invalid/#/jobs/5".to_owned()));
            dialog.open.set_label("Open Job #5");
            run_until(|| says("Transcribing…"));
            // A private session pauses the questions about this job; it does not give it up.
            set_private_session(&mut state.borrow_mut(), true);
            set_private_session(&mut state.borrow_mut(), false);
            assert!(!dialog.canceled.get() && dialog.watching.get());
            button.emit_clicked();
            assert!(offers("Open Job #5") && offers("Open Scribe Queue"));
            assert!(!offers("Show as Subtitles"));
            dialog.watching.set(false);
            dialog.transcript.set(Some(7));
            run_until(|| says("Transcript ready") && offers("Show as Subtitles"));

            // Asking again shows the finished one; nothing is sent twice.
            open_scribe_send(&parent, &state, &Rc::new(StatusToast::new()));
            assert!(dialog.window.is_visible());
            assert_eq!(state.borrow().scribe_send.dialogs.len(), 1);
            assert_eq!(fetches.load(Ordering::Acquire), 2);

            // A job without a transcript can be sent again.
            dialog.window.close();
            dialog.transcript.set(None);
            dialog.again.set(true);
            dialog.notice(
                "danger",
                "Scribe did not finish this video",
                "Job 5 failed.",
            );
            run_until(|| says("Check Scribe"));
            // The button opens the window, and only a press there sends it.
            button.emit_clicked();
            assert!(dialog.window.is_visible() && dialog.send.get_visible());
            assert_eq!(fetches.load(Ordering::Acquire), 2);
            dialog.send.emit_clicked();
            run_until(|| fetches.load(Ordering::Acquire) == 3);
            assert!(dialog.link.borrow().is_none());
            dialog.cancel_sending();
            run_until(|| !dialog.sending.get());

            state.borrow_mut().current_url = Some("https://example.org/film.mp4".to_owned());
            run_until(|| !button.is_visible());
            dialog.window.destroy();
            parent.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn quitting_during_the_fetch_leaves_no_audio_or_subtitle_files() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let state = playing("https://youtu.be/dQw4w9WgXcQ");
            let staged = Arc::new(Mutex::new(None::<PathBuf>));
            let seen = Arc::clone(&staged);
            let dialog = open_window(
                &parent,
                &state,
                "https://scribe.invalid",
                Box::new(move |_, staging, cancel| {
                    let audio = staging.join("audio.m4a");
                    std::fs::write(&audio, b"aac").map_err(|_| "write")?;
                    *seen.lock().unwrap() = Some(audio);
                    while !cancel.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(CANCELED)
                }),
            );
            let subtitles = tempfile::Builder::new()
                .suffix(".srt")
                .tempfile()
                .unwrap()
                .into_temp_path();
            let subtitle_file = subtitles.to_path_buf();
            state.borrow_mut().scribe_send.subtitles.push(subtitles);
            dialog.send.emit_clicked();
            run_until(|| staged.lock().unwrap().is_some());

            shutdown_scribe_send(&state).unwrap().join().unwrap();
            let audio = staged.lock().unwrap().clone().unwrap();
            assert!(!audio.exists());
            assert!(!subtitle_file.exists());
            dialog.window.destroy();
            parent.close();
        });
    }
}
