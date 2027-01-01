//! Save video through the session's Save Video coordinator (#993).
//!
//! [`SessionSaveVideo`] decides whether a video can be saved, names it, checks the
//! chosen destination, downloads or copies, publishes the file without overwriting
//! and remembers where it went. This shell fills in what the player knows, presents
//! the native save picker and the progress window, and shows the coordinator's toasts.

use super::*;

use std::thread::JoinHandle;

use okp_core::save_export::SavePickerOutcome;
use okp_core::url_resolver;
use okp_session::save_video::{
    PrepareInput, SaveVideoActionResult, SaveVideoEvent, SessionSaveVideo,
};

const SAVE_JOB_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// The shell's handle on the session's Save Video coordinator.
pub(crate) struct SaveVideoSession {
    save: SessionSaveVideo,
    progress: Option<SaveProgressDialog>,
    poller: Option<glib::SourceId>,
}

impl SaveVideoSession {
    pub(crate) fn with_data_dir(data_dir: Option<PathBuf>) -> Self {
        Self {
            // The shell polls the coordinator on its own timer while a job runs.
            save: SessionSaveVideo::new(data_dir, Arc::new(|| {})),
            progress: None,
            poller: None,
        }
    }
}

impl Default for SaveVideoSession {
    fn default() -> Self {
        Self::with_data_dir(saved_video_data_dir())
    }
}

/// Show a Save video toast; under `OKP_DEBUG_INTERACTIONS` also print it for smokes.
fn save_video_notice(status_toast: &StatusToast, message: &str) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!("interaction: save-video-notice={message}");
    }
    status_toast.show(message);
}

/// Test-only: start Save video for the online video given at launch once it plays, as
/// the More menu row would.
pub(crate) fn start_save_video_after_load_for_tests(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    if env::var_os("OKP_OPEN_SAVE_VIDEO_AFTER_LOAD").is_none() {
        return;
    }
    let parent = parent.clone();
    let state = Rc::clone(state);
    let status_toast = Rc::clone(status_toast);
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let url = {
            let player = state.borrow();
            (player.media_load_state == network_media::MediaLoadState::Playing)
                .then(|| player.current_url.clone())
                .flatten()
        };
        match url {
            Some(url) => {
                start_save_video(
                    &parent,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                    url,
                    None,
                );
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}

/// What the coordinator needs from the player to prepare saving `original_url`.
fn prepare_input(
    player: &mut PlayerState,
    original_url: String,
    requested_title: Option<String>,
) -> PrepareInput {
    let format_selector = crate::playlist_ops::replay_format(player, &original_url);
    let yt_dlp_available = player.url_resolver.discover().is_some();
    let private_at_start = player.private_session;
    let current_title = (current_history_source(player)
        == Some(PlaylistItem::Url(original_url.clone())))
    .then(|| current_media_title(player));
    let history_title = player
        .history
        .search("")
        .into_iter()
        .find(|item| item.path == original_url)
        .map(|item| item.title);
    let acquired_replay = if private_at_start {
        None
    } else {
        player
            .playing_replay
            .as_ref()
            .filter(|copy| {
                player.media_load_state == network_media::MediaLoadState::Playing
                    && player.replay_engine_path.as_ref() == Some(&copy.path)
                    && player.current_url.as_deref() == Some(original_url.as_str())
                    && !player.opening_from_private
                    && !player.remote.is_unnamed(player.source_generation)
            })
            .cloned()
            .or_else(|| {
                player
                    .replay_cache
                    .acquire(&original_url, format_selector.as_deref())
            })
    };
    PrepareInput {
        original_url,
        requested_title,
        current_title,
        history_title,
        format_selector,
        private_at_start,
        // The engine's ytdl hook does not report liveness; the download probe refuses
        // a live stream.
        is_live: false,
        yt_dlp_available,
        acquired_replay,
    }
}

/// Prepare saving `original_url`: from a finished cache copy, from the download the cache is
/// running for the same video, or by a download of its own.
fn prepare_save(
    player: &mut PlayerState,
    original_url: String,
    requested_title: Option<String>,
) -> SaveVideoActionResult {
    let mut input = prepare_input(player, original_url, requested_title);
    let share = if input.private_at_start || input.acquired_replay.is_some() {
        None
    } else {
        player
            .replay_cache
            .session_cache()
            .share_download(&input.original_url, input.format_selector.as_deref())
    };
    let streaming = player.current_url.as_deref() == Some(input.original_url.as_str())
        && player.media_load_state == network_media::MediaLoadState::Playing;
    if !input.private_at_start
        && input.acquired_replay.is_none()
        && share.is_none()
        && permits_legacy_replay(player, &input.original_url)
        && (!input.yt_dlp_available
            || !streaming && player.settings.preferred_audio_language().is_empty())
    {
        input.acquired_replay = url_resolver::LEGACY_REPLAY_SELECTORS
            .into_iter()
            .find_map(|selector| player.replay_cache.acquire(&input.original_url, selector));
    }
    player.save_video.save.prepare_sharing(input, share)
}

/// Save video (the More menu row, or a History row with its title).
pub(crate) fn start_save_video(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    original_url: String,
    requested_title: Option<String>,
) {
    let result = {
        let mut player = state.borrow_mut();
        prepare_save(&mut player, original_url, requested_title)
    };
    log_save_timing("prepare");
    report_save_result("prepare", &result);
    match result {
        SaveVideoActionResult::Prepared {
            job_id,
            suggested_filename,
            required_extension,
            ..
        } => open_save_destination_dialog(
            parent,
            state,
            status_toast,
            job_id,
            suggested_filename,
            required_extension,
        ),
        SaveVideoActionResult::Unavailable { message } => {
            save_video_notice(&status_toast, &message);
        }
        SaveVideoActionResult::Started { .. }
        | SaveVideoActionResult::ChooseAgain { .. }
        | SaveVideoActionResult::Done {} => {}
    }
}

/// Run a picker outcome on a later main-loop turn, as the native dialog's callback does.
///
/// An idle source (priority 200) never runs while default-priority work stays ready: a busy
/// player under CI load kept the test picker waiting until the smoke gave up and closed the
/// session, and the destination then met a closing coordinator (#1209). A zero-delay timeout
/// at default priority takes its turn alongside that work.
fn dispatch_picker_outcome(outcome: impl FnOnce() + 'static) -> glib::SourceId {
    glib::timeout_add_local_once(Duration::ZERO, outcome)
}

/// Under `OKP_DEBUG_INTERACTIONS`, print when a Save video step happened on the monotonic
/// clock, so a failed smoke shows the order of prepare, destination and shutdown.
pub(crate) fn log_save_timing(event: &str) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!(
            "interaction: save-video-timing={event} monotonic_ms={}",
            monotonic_millis()
        );
    }
}

/// `CLOCK_MONOTONIC` in milliseconds, comparable with `time.monotonic()` in the smokes.
pub(crate) fn monotonic_millis() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    (now.tv_sec as u64) * 1000 + (now.tv_nsec as u64) / 1_000_000
}

fn report_save_result(action: &str, result: &SaveVideoActionResult) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
        && let Ok(json) = serde_json::to_string(result)
    {
        eprintln!("interaction: save-video-action={action} result={json}");
    }
}

/// Ask where to save `job_id`; the choice (or its dismissal) goes to the coordinator.
fn open_save_destination_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    job_id: u64,
    suggested_filename: String,
    required_extension: String,
) {
    let parent_for_result = parent.clone();
    let on_outcome = move |outcome: SavePickerOutcome| {
        destination_chosen(&parent_for_result, &state, &status_toast, job_id, outcome);
    };

    // Test-only: skip the picker and save into this folder under the suggested name.
    // Still asynchronous like the native dialog, but at default priority (#1209, #1276).
    if let Some(dir) = env::var_os("OKP_SAVE_VIDEO_DESTINATION_DIR") {
        let path = PathBuf::from(dir).join(&suggested_filename);
        log_save_timing("destination-queued");
        dispatch_picker_outcome(move || {
            log_save_timing("destination-dispatch");
            on_outcome(SavePickerOutcome::Selected(path));
        });
        return;
    }

    let dialog = gtk::FileDialog::builder()
        .title("Save video")
        .accept_label("Save")
        .initial_name(suggested_filename.as_str())
        .modal(true)
        .build();
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    let format_filter = gtk::FileFilter::new();
    format_filter.set_name(Some(&format!(
        "{} video",
        required_extension.to_ascii_uppercase()
    )));
    format_filter.add_pattern(&format!("*.{required_extension}"));
    filters.append(&format_filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&format_filter));

    dialog.save(
        Some(parent),
        None::<&gtk::gio::Cancellable>,
        move |result| on_outcome(native_save_dialog_outcome(result)),
    );
}

fn destination_chosen(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    job_id: u64,
    outcome: SavePickerOutcome,
) {
    let (result, events) = {
        let mut player = state.borrow_mut();
        match outcome {
            SavePickerOutcome::Selected(path) => {
                let yt_dlp = player.url_resolver.discover();
                player.save_video.save.confirm_destination(
                    job_id,
                    path.to_string_lossy().into_owned(),
                    yt_dlp,
                )
            }
            SavePickerOutcome::Cancelled => player.save_video.save.dismiss_picker(job_id, None),
            SavePickerOutcome::Failed(error) => {
                player.save_video.save.dismiss_picker(job_id, Some(error))
            }
        }
    };
    report_save_result("destination", &result);
    match result {
        SaveVideoActionResult::Started { .. } => {
            open_progress_window(parent, state);
            ensure_save_poller(parent, state, status_toast);
        }
        SaveVideoActionResult::ChooseAgain {
            message,
            suggested_filename,
            required_extension,
            ..
        } => {
            save_video_notice(status_toast, &message);
            open_save_destination_dialog(
                parent,
                Rc::clone(state),
                Rc::clone(status_toast),
                job_id,
                suggested_filename,
                required_extension,
            );
        }
        SaveVideoActionResult::Unavailable { message } => {
            save_video_notice(status_toast, &message);
        }
        SaveVideoActionResult::Prepared { .. } | SaveVideoActionResult::Done {} => {}
    }
    apply_save_events(parent, state, status_toast, events);
}

#[allow(deprecated)]
fn open_progress_window(parent: &gtk::ApplicationWindow, state: &Rc<RefCell<PlayerState>>) {
    let title = state
        .borrow()
        .save_video
        .save
        .view(None, false)
        .title
        .unwrap_or_default();
    let progress = SaveProgressDialog::new(parent, &title);

    let cancel_state = Rc::downgrade(state);
    progress.dialog.connect_response(move |_, response| {
        if response == gtk::ResponseType::Cancel
            && let Some(state) = cancel_state.upgrade()
        {
            cancel_save_video(&state);
        }
    });
    let close_state = Rc::downgrade(state);
    progress.dialog.connect_close_request(move |_| {
        if let Some(state) = close_state.upgrade()
            && let Ok(player) = state.try_borrow()
            && player.save_video.save.view(None, false).can_cancel
        {
            drop(player);
            cancel_save_video(&state);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    progress.present();
    if let Some(previous) = state.borrow_mut().save_video.progress.replace(progress) {
        previous.dialog.destroy();
    }
}

fn cancel_save_video(state: &Rc<RefCell<PlayerState>>) {
    // Events from a cancel go out with the next poll; the poller is running.
    let (result, events) = state.borrow_mut().save_video.save.cancel(None);
    report_save_result("cancel", &result);
    let mut player = state.borrow_mut();
    for event in events {
        if let SaveVideoEvent::Progress {
            stage_label,
            progress_fraction,
            can_cancel,
            ..
        } = event
            && let Some(progress) = player.save_video.progress.as_mut()
        {
            progress.update(&stage_label, progress_fraction);
            progress.set_cancel_sensitive(can_cancel);
        }
    }
}

/// Poll the coordinator until the job ends: progress reaches the window, the outcome
/// becomes a toast (or a new destination choice).
fn ensure_save_poller(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    if state.borrow().save_video.poller.is_some() {
        return;
    }
    let parent = parent.clone();
    let weak_state = Rc::downgrade(state);
    let status_toast = Rc::clone(status_toast);
    let source = glib::timeout_add_local(SAVE_JOB_POLL_INTERVAL, move || {
        let Some(state) = weak_state.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let events = {
            let mut player = state.borrow_mut();
            let private_at_completion = player.private_session;
            player.save_video.save.poll(private_at_completion)
        };
        apply_save_events(&parent, &state, &status_toast, events);
        let running = {
            let player = state.borrow();
            player
                .save_video
                .save
                .view(None, false)
                .target_path
                .is_some()
        };
        if running {
            glib::ControlFlow::Continue
        } else {
            state.borrow_mut().save_video.poller = None;
            glib::ControlFlow::Break
        }
    });
    state.borrow_mut().save_video.poller = Some(source);
}

fn close_progress_window(state: &Rc<RefCell<PlayerState>>) {
    let progress = state.borrow_mut().save_video.progress.take();
    if let Some(progress) = progress {
        progress.dialog.destroy();
    }
}

fn apply_save_events(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    events: Vec<SaveVideoEvent>,
) {
    for event in events {
        match event {
            SaveVideoEvent::Progress {
                stage_label,
                progress_fraction,
                can_cancel,
                ..
            } => {
                if let Some(progress) = state.borrow_mut().save_video.progress.as_mut() {
                    progress.update(&stage_label, progress_fraction);
                    progress.set_cancel_sensitive(can_cancel);
                }
            }
            SaveVideoEvent::ChooseAgain {
                job_id,
                message,
                suggested_filename,
                required_extension,
            } => {
                close_progress_window(state);
                save_video_notice(status_toast, &message);
                open_save_destination_dialog(
                    parent,
                    Rc::clone(state),
                    Rc::clone(status_toast),
                    job_id,
                    suggested_filename,
                    required_extension,
                );
            }
            SaveVideoEvent::Saved { notice, .. } => {
                close_progress_window(state);
                save_video_notice(status_toast, &notice);
            }
            SaveVideoEvent::Canceled { message, .. } | SaveVideoEvent::Failed { message, .. } => {
                close_progress_window(state);
                save_video_notice(status_toast, &message);
            }
            SaveVideoEvent::Dismissed { .. } => close_progress_window(state),
        }
    }
}

/// On window close: stop the coordinator for good. A canceled copy's worker comes back
/// so the loop can let it remove its partial file before the app quits.
pub(crate) fn shutdown_save_video(state: &Rc<RefCell<PlayerState>>) -> Option<JoinHandle<()>> {
    log_save_timing("shutdown");
    let mut player = state.borrow_mut();
    if let Some(poller) = player.save_video.poller.take() {
        poller.remove();
    }
    if let Some(progress) = player.save_video.progress.take() {
        progress.dialog.destroy();
    }
    player.save_video.save.shutdown_detached()
}

/// How long the process waits, once its window has closed, for file work to finish. As long
/// as the shared session waits for the saved queue: a busy disk needs more than a second for
/// one flush (#1374).
pub(crate) const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);

pub(crate) fn finish_after_save_shutdown(
    application: &impl IsA<gtk::gio::Application>,
    worker: Option<JoinHandle<()>>,
    finish: impl FnOnce() + 'static,
) {
    finish_after(application, worker, SHUTDOWN_GRACE, finish);
}

pub(crate) fn finish_after(
    application: &impl IsA<gtk::gio::Application>,
    worker: Option<JoinHandle<()>>,
    grace: Duration,
    finish: impl FnOnce() + 'static,
) {
    let Some(worker) = worker else {
        glib::idle_add_local_once(finish);
        return;
    };
    // Keep the loop alive briefly after its last window closes so normal I/O
    // can observe cancellation and remove its owned partial before app.quit().
    let hold = application.hold();
    let deadline = Instant::now() + grace;
    let mut worker = Some(worker);
    let mut finish = Some(finish);
    let mut hold = Some(hold);
    glib::timeout_add_local(Duration::from_millis(10), move || {
        let completed = worker.as_ref().is_some_and(|worker| worker.is_finished());
        if !completed && Instant::now() < deadline {
            return glib::ControlFlow::Continue;
        }
        if completed {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        } else {
            // A blocked kernel operation cannot be cancelled safely in-process.
            // App exit stays bounded; crash/forced-exit cleanup is best effort.
            eprintln!("Background file work did not stop within its shutdown grace period");
            drop(worker.take());
        }
        if let Some(finish) = finish.take() {
            finish();
        }
        drop(hold.take());
        glib::ControlFlow::Break
    });
}

#[allow(deprecated)]
struct SaveProgressDialog {
    dialog: gtk::Dialog,
    status: gtk::Label,
    progress: gtk::ProgressBar,
}

#[allow(deprecated)]
impl SaveProgressDialog {
    fn new(parent: &gtk::ApplicationWindow, title: &str) -> Self {
        let dialog = gtk::Dialog::builder()
            .title("Save video")
            .transient_for(parent)
            .modal(false)
            .build();
        window_frame::command(&dialog);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);

        let content = dialog.content_area();
        content.set_spacing(10);
        content.set_margin_top(14);
        content.set_margin_end(14);
        content.set_margin_bottom(14);
        content.set_margin_start(14);
        content.append(&command_dialog_title("Save video"));

        let file = gtk::Label::new(Some(title));
        file.add_css_class("okp-info-label");
        file.set_xalign(0.0);
        file.set_wrap(true);
        file.set_max_width_chars(52);
        content.append(&file);

        let status = gtk::Label::new(None);
        status.add_css_class("okp-info-label");
        status.set_xalign(0.0);
        content.append(&status);

        let progress = gtk::ProgressBar::new();
        progress.set_show_text(false);
        content.append(&progress);

        Self {
            dialog,
            status,
            progress,
        }
    }

    fn update(&mut self, stage_label: &str, fraction: Option<f64>) {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some()
            && self.status.text().as_str() != stage_label
        {
            eprintln!("interaction: save-video-stage={stage_label}");
        }
        self.status.set_text(stage_label);
        match fraction {
            Some(fraction) => self.progress.set_fraction(fraction.clamp(0.0, 1.0)),
            None => self.progress.pulse(),
        }
    }

    fn set_cancel_sensitive(&self, sensitive: bool) {
        if let Some(button) = self.dialog.widget_for_response(gtk::ResponseType::Cancel) {
            button.set_sensitive(sensitive);
        }
    }

    fn present(&self) {
        self.dialog.present();
    }
}

pub(crate) fn native_save_dialog_outcome(
    result: Result<gtk::gio::File, glib::Error>,
) -> SavePickerOutcome {
    match result {
        Ok(file) => match file.path() {
            Some(path) => SavePickerOutcome::Selected(path),
            None => SavePickerOutcome::Failed(
                "file dialog selection is not a local filesystem path".to_owned(),
            ),
        },
        Err(error) if native_file_dialog_was_cancelled(&error) => SavePickerOutcome::Cancelled,
        Err(error) => SavePickerOutcome::Failed(error.to_string()),
    }
}

/// Where the coordinator keeps `saved-videos.json` (the file Linux always used).
fn saved_video_data_dir() -> Option<PathBuf> {
    if let Some(state_home) = env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(state_home).join("ok-player"));
    }
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/ok-player"))
}

#[cfg(test)]
pub(crate) static SAVE_SHUTDOWN_CONTEXT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::mpsc;
    use std::thread;

    use okp_core::save_export::{
        SaveExportCancellation, SaveExportError, SaveExportRequest, export_saved_video,
    };

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn save_video_exports_legacy_copies_offline() {
        crate::tests::on_gtk_thread(|| {
            use crate::tests::queue_resume::{PAGE, cached_youtube_fixture};

            for (legacy_selector, playing) in [
                (None, false),
                (Some(url_resolver::DEFAULT_YTDL_FORMAT), false),
                (None, true),
            ] {
                let root = tempfile::tempdir().unwrap();
                let cache_dir = root.path().join("cache");
                let copy = cached_youtube_fixture(&cache_dir, legacy_selector, true);
                let mut player = PlayerState {
                    replay_cache: ReplayCacheRuntime::without_tool_for_tests(cache_dir),
                    save_video: SaveVideoSession::with_data_dir(None),
                    ..PlayerState::default()
                };
                player.settings.set_replay_cache_enabled(true);
                player
                    .url_resolver
                    .configure(url_resolver::UrlResolverMode::Missing, None, None)
                    .unwrap();
                let state = Rc::new(RefCell::new(player));
                let toast = Rc::new(StatusToast::new());
                if playing {
                    let silent = [("ao".to_owned(), "null".to_owned())];
                    let mut mpv = Mpv::new_headless_with_options(&silent).unwrap();
                    mpv.start_event_pump();
                    state.borrow_mut().mpv = Some(mpv);
                    assert!(load_history_url(&state, PAGE.to_owned()));
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while state.borrow().media_load_state != network_media::MediaLoadState::Playing
                    {
                        drain_mpv_events(&state, &toast);
                        assert!(Instant::now() < deadline, "the saved copy did not load");
                        thread::sleep(Duration::from_millis(5));
                    }
                    // The next open would use the new selector. Save the copy already playing.
                    state
                        .borrow_mut()
                        .settings
                        .set_raw_mpv_config("ytdl-format=best[height<=720]");
                }
                let SaveVideoActionResult::Prepared { job_id, .. } = prepare_save(
                    &mut state.borrow_mut(),
                    PAGE.to_owned(),
                    Some("Saved".into()),
                ) else {
                    panic!("Save Video must work with a legacy copy and no extractor");
                };
                let path = root.path().join("saved.mkv");
                let window = gtk::ApplicationWindow::builder()
                    .application(&crate::tests::test_application())
                    .build();
                destination_chosen(
                    &window,
                    &state,
                    &toast,
                    job_id,
                    SavePickerOutcome::Selected(path.clone()),
                );
                let context = glib::MainContext::default();
                let deadline = Instant::now() + Duration::from_secs(10);
                while state.borrow().save_video.poller.is_some() {
                    context.iteration(false);
                    assert!(Instant::now() < deadline, "Save Video did not finish");
                    thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(fs::read(path).unwrap(), fs::read(copy).unwrap());
            }
        });
    }

    #[test]
    fn save_video_prefers_the_network_selector_to_a_legacy_copy() {
        use crate::tests::queue_resume::{PAGE, cached_youtube_fixture};

        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("cache");
        cached_youtube_fixture(&cache_dir, Some(url_resolver::DEFAULT_YTDL_FORMAT), true);
        let tool = root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&tool, "#!/bin/sh\nexit 1\n");
        let mut player = PlayerState {
            current_url: Some(PAGE.to_owned()),
            media_load_state: network_media::MediaLoadState::Playing,
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            replay_cache: ReplayCacheRuntime::new(cache_dir, Some(tool.clone())),
            ..PlayerState::default()
        };
        let action = okp_session::audio_settings::AudioSettingsAction::SetLanguage {
            language: "jpn".to_owned(),
        };
        okp_session::audio_settings::edit_mpv_audio_settings(&mut player.settings, None, &action);
        player.url_resolver.set_youtube_audio_language("jpn");
        player
            .url_resolver
            .configure(
                url_resolver::UrlResolverMode::Executable,
                Some(tool.to_string_lossy().into_owned()),
                None,
            )
            .unwrap();
        assert!(matches!(
            prepare_save(&mut player, PAGE.to_owned(), None),
            SaveVideoActionResult::Prepared {
                from_cache: false,
                ..
            }
        ));
    }

    /// #812: a save of the video the cache is downloading joins that download.
    #[test]
    fn a_save_joins_the_running_cache_download() {
        save_from_existing_page_cache(false);
    }

    #[test]
    fn a_save_reuses_a_completed_page_download() {
        save_from_existing_page_cache(true);
    }

    fn save_from_existing_page_cache(ready: bool) {
        let root = tempfile::tempdir().unwrap();
        let tool = root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &tool,
            r#"#!/bin/sh
case " $* " in
    *" --dump-single-json "*) echo '{"title":"Fixture","duration":90,"url":"http://127.0.0.1:9/video.mp4","vcodec":"mp4v","acodec":"mp4a"}' ;;
    *) exec sleep 600 ;;
esac
"#,
        );
        let url = "https://vimeo.com/1234";
        let mut player = PlayerState {
            replay_cache: ReplayCacheRuntime::new(root.path().join("cache"), Some(tool.clone())),
            ..PlayerState::default()
        };
        player.save_video = SaveVideoSession::with_data_dir(None);
        player
            .url_resolver
            .configure(
                okp_core::url_resolver::UrlResolverMode::Executable,
                Some(tool.to_string_lossy().into_owned()),
                None,
            )
            .unwrap();
        player
            .url_resolver
            .start_when_ready(url.to_owned(), None, 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(completion) = player.url_resolver.poll() {
                assert!(completion.outcome.is_ok());
                break;
            }
            assert!(Instant::now() < deadline, "fixture resolver timed out");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            player.url_resolver.playing_format_for(url),
            Some(url_resolver::DEFAULT_YTDL_FORMAT)
        );

        if ready {
            use okp_core::media_download::{DownloadJobId, DownloadedMedia};
            use okp_core::replay_cache::ReplayCache;

            let cache =
                ReplayCache::open(root.path().join("cache/replay-cache"), 1024 * 1024).unwrap();
            let staging = cache.begin_download(url, DownloadJobId(1)).unwrap();
            let path = staging
                .download_target()
                .staging_directory
                .join("media.mp4");
            fs::write(&path, b"cached media").unwrap();
            cache
                .complete_download(staging, DownloadedMedia::new(path, 12).unwrap(), 1)
                .unwrap();
            drop(cache);
            assert!(matches!(
                prepare_save(&mut player, url.to_owned(), None),
                SaveVideoActionResult::Prepared {
                    from_cache: true,
                    ..
                }
            ));
            return;
        }

        let selector = crate::playlist_ops::replay_format(&player, url);
        let cache = player.replay_cache.session_cache();
        cache.offer_stream(url.to_owned(), 1, selector.clone());
        cache.poll(1, Some(url), Some(30.0), true, false);
        assert!(cache.is_downloading());

        let SaveVideoActionResult::Prepared { job_id, .. } =
            prepare_save(&mut player, url.to_owned(), None)
        else {
            panic!("the save was refused");
        };
        let joinable = |player: &mut PlayerState| {
            player
                .replay_cache
                .session_cache()
                .share_download(url, selector.as_deref())
                .is_some()
        };
        assert!(!joinable(&mut player), "the save has the place");
        player.save_video.save.dismiss_picker(job_id, None);
        assert!(joinable(&mut player), "a dismissed chooser gives it up");
    }

    #[test]
    fn native_picker_distinguishes_local_selection_cancel_and_failure() {
        assert_eq!(
            native_save_dialog_outcome(Ok(gtk::gio::File::for_path("/videos/chosen.mkv"))),
            SavePickerOutcome::Selected(PathBuf::from("/videos/chosen.mkv"))
        );
        for error in [
            glib::Error::new(gtk::DialogError::Cancelled, "cancelled"),
            glib::Error::new(gtk::DialogError::Dismissed, "dismissed"),
            glib::Error::new(gtk::gio::IOErrorEnum::Cancelled, "cancelled"),
        ] {
            assert_eq!(
                native_save_dialog_outcome(Err(error)),
                SavePickerOutcome::Cancelled
            );
        }
        assert!(matches!(
            native_save_dialog_outcome(Err(glib::Error::new(
                gtk::gio::IOErrorEnum::Failed,
                "portal unavailable"
            ))),
            SavePickerOutcome::Failed(error) if error.contains("portal unavailable")
        ));
    }

    /// Iterate `context` up to `turns` times while a default-priority source stays ready,
    /// and report whether the callback queued by `queue` ran (#1209).
    fn runs_under_default_priority_load(
        context: &glib::MainContext,
        queue: impl FnOnce(Rc<Cell<bool>>),
        turns: usize,
    ) -> bool {
        let busy = glib::timeout_add_local(Duration::ZERO, || glib::ControlFlow::Continue);
        let ran = Rc::new(Cell::new(false));
        queue(Rc::clone(&ran));
        for _ in 0..turns {
            if ran.get() {
                break;
            }
            context.iteration(false);
        }
        let ran_under_load = ran.get();
        busy.remove();
        // Drain whatever is still queued so the next case starts clean.
        while context.iteration(false) {}
        ran_under_load
    }

    #[test]
    fn test_picker_outcome_runs_while_default_priority_work_stays_ready() {
        let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let context = glib::MainContext::default();
        let _context_guard = context.acquire().unwrap();

        // Negative control: the idle source the test picker used before #1209 starves.
        let idle_ran = runs_under_default_priority_load(
            &context,
            |ran| {
                glib::idle_add_local_once(move || ran.set(true));
            },
            64,
        );
        assert!(!idle_ran, "an idle source ran under default-priority load");

        for _ in 0..20 {
            let dispatched = runs_under_default_priority_load(
                &context,
                |ran| {
                    dispatch_picker_outcome(move || ran.set(true));
                },
                64,
            );
            assert!(
                dispatched,
                "the picker outcome starved behind default-priority work"
            );
        }
    }

    #[test]
    fn test_picker_outcome_stays_asynchronous() {
        let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let context = glib::MainContext::default();
        let _context_guard = context.acquire().unwrap();
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        dispatch_picker_outcome(move || flag.set(true));
        assert!(!ran.get(), "the picker outcome ran inside the caller");
        for _ in 0..8 {
            if ran.get() {
                break;
            }
            context.iteration(false);
        }
        assert!(ran.get());
    }

    #[test]
    fn normal_application_shutdown_waits_for_owned_partial_cleanup() {
        let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK.lock().unwrap();
        let context = glib::MainContext::default();
        let _context_guard = context.acquire().unwrap();
        let main_loop = glib::MainLoop::new(Some(&context), false);
        let application = gtk::gio::Application::new(None, gtk::gio::ApplicationFlags::NON_UNIQUE);
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join("completed.mkv");
        fs::write(&source, b"completed media").unwrap();
        let destination = tempfile::tempdir().unwrap();
        let target = destination.path().join("saved.mkv");
        let cancellation = SaveExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        let (started, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _source_guard = staging;
            let result = export_saved_video(
                SaveExportRequest::new("https://example.com/video", source, target),
                &worker_cancellation,
                |_| {
                    started.send(()).unwrap();
                    resume.recv().unwrap();
                },
            );
            assert!(matches!(result, Err(SaveExportError::Cancelled)));
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 1);
        cancellation.cancel();
        let quit_loop = main_loop.clone();
        finish_after_save_shutdown(&application, Some(worker), move || quit_loop.quit());
        release.send(()).unwrap();
        main_loop.run();
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
    }

    #[test]
    fn gtk_save_session_startup_recovers_orphaned_staging_without_touching_siblings() {
        use okp_core::save_export::{
            SAVE_STAGING_MANIFEST_FILENAME, SAVE_STAGING_MANIFEST_VERSION, SaveStagingKind,
            SaveStagingManifest, SaveStagingRecord,
        };

        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        let dest_dir = root.path().join("downloads");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&dest_dir).unwrap();

        let orphan = dest_dir.join(".clip.mkv.ok-player-crash1.partial");
        let final_file = dest_dir.join("clip.mkv");
        let sibling = dest_dir.join("keep.mkv");
        fs::write(&orphan, b"orphan").unwrap();
        fs::write(&final_file, b"final").unwrap();
        fs::write(&sibling, b"sibling").unwrap();

        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = child.id();
        let _ = child.wait();

        let manifest = SaveStagingManifest {
            version: SAVE_STAGING_MANIFEST_VERSION,
            entries: vec![SaveStagingRecord {
                staging_path: orphan.clone(),
                kind: SaveStagingKind::CopyPartialFile,
                target_file_name: "clip.mkv".to_owned(),
                owner_pid: dead_pid,
                owner_started: None,
                created_at_unix: 1,
            }],
        };
        fs::write(
            state_dir.join(SAVE_STAGING_MANIFEST_FILENAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let _session = SaveVideoSession::with_data_dir(Some(state_dir.clone()));

        assert!(!orphan.exists());
        assert_eq!(fs::read(&final_file).unwrap(), b"final");
        assert_eq!(fs::read(&sibling).unwrap(), b"sibling");
        assert!(!state_dir.join(SAVE_STAGING_MANIFEST_FILENAME).exists());
    }
}
