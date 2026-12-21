use super::*;

const APP_SHUTDOWN_DEADLINE: Duration = Duration::from_secs(2);

struct AppShutdownWatchdog {
    cancel: Option<mpsc::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl AppShutdownWatchdog {
    fn arm() -> Self {
        let (cancel, cancellation) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("okp-app-shutdown-watchdog".to_owned())
            .spawn(move || {
                if cancellation.recv_timeout(APP_SHUTDOWN_DEADLINE).is_err() {
                    eprintln!(
                        "Application shutdown exceeded the {:?} deadline; exiting now",
                        APP_SHUTDOWN_DEADLINE
                    );
                    exit_without_destructors(0);
                }
            })
            .unwrap_or_else(|error| {
                eprintln!("Failed to arm the application shutdown watchdog: {error}");
                exit_without_destructors(1);
            });
        Self {
            cancel: Some(cancel),
            join: Some(join),
        }
    }
}

impl Drop for AppShutdownWatchdog {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn exit_without_destructors(status: libc::c_int) -> ! {
    // SAFETY: `_exit` is the final shutdown fallback. It does not return or
    // access Rust-owned state after terminating the current process.
    unsafe { libc::_exit(status) }
}

pub(crate) fn shortcut_modifiers_from_event(modifiers: gdk::ModifierType) -> ShortcutModifiers {
    ShortcutModifiers {
        ctrl: modifiers.contains(gdk::ModifierType::CONTROL_MASK),
        alt: modifiers.contains(gdk::ModifierType::ALT_MASK),
        shift: modifiers.contains(gdk::ModifierType::SHIFT_MASK),
        // Cmd is the macOS Command key; Super stays masked out on Linux.
        cmd: false,
    }
}

pub(crate) fn resolved_shortcut_bindings(
    settings: &settings::SettingsStore,
) -> Result<Vec<ShortcutBinding>, shortcuts::ShortcutConfigError> {
    shortcuts::resolved_bindings_from_text(settings.raw_keybindings_config(), &GdkKeyNames)
}

/// The key bound to `action` right now, as the bar, the menu and Home print it: the
/// user's own binding when they changed it, never a key that does nothing. Empty when the
/// action has no binding.
pub(crate) fn shortcut_hint(settings: &settings::SettingsStore, action: ShortcutAction) -> String {
    let bindings =
        resolved_shortcut_bindings(settings).unwrap_or_else(|_| shortcuts::default_bindings());
    shortcut_hint_in(&bindings, action)
}

pub(crate) fn shortcut_hint_in(bindings: &[ShortcutBinding], action: ShortcutAction) -> String {
    bindings
        .iter()
        .find(|binding| binding.action == action)
        .map(|binding| binding.chord.label())
        .unwrap_or_default()
}

pub(crate) fn keyboard_action_for_event(
    settings: &settings::SettingsStore,
    key: gdk::Key,
    modifiers: gdk::ModifierType,
) -> Option<ShortcutAction> {
    let bindings = resolved_shortcut_bindings(settings).unwrap_or_else(|error| {
        eprintln!(
            "Ignoring custom keybindings at line {}: {}",
            error.line, error.message
        );
        shortcuts::default_bindings()
    });

    let key_name = key.to_lower().name()?;
    shortcuts::action_for_key(
        &bindings,
        key_name.as_str(),
        shortcut_modifiers_from_event(modifiers),
    )
}

pub(crate) fn shortcut_chord_from_event(
    key: gdk::Key,
    modifiers: gdk::ModifierType,
) -> Result<ShortcutChord, &'static str> {
    let key_name = key.to_lower().name();
    shortcuts::chord_from_captured_key(
        key_name.as_deref(),
        shortcut_modifiers_from_event(modifiers),
    )
}

pub(crate) fn is_canonical_player_space(key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
    key == gdk::Key::space
        && shortcut_modifiers_from_event(modifiers) == ShortcutModifiers::default()
}

pub(crate) fn focus_owns_space(window: &impl IsA<gtk::Window>) -> bool {
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        if widget.has_css_class("is-capturing")
            || (widget.has_css_class("okp-status-toast-path") && widget.is_mapped())
        {
            return true;
        }
        if let Ok(editable) = widget.clone().downcast::<gtk::Editable>()
            && editable.is_editable()
        {
            return true;
        }
        if let Ok(text_view) = widget.clone().downcast::<gtk::TextView>()
            && text_view.is_editable()
        {
            return true;
        }
        current = widget.parent();
    }
    false
}

pub(crate) fn youtube_control_owns_key(window: &impl IsA<gtk::Window>, key: gdk::Key) -> bool {
    if focus_owns_space(window) {
        return true;
    }
    let activate = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space);
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        if widget.is::<gtk::Popover>()
            || widget.is::<gtk::Editable>()
            || (activate
                && (widget.is::<gtk::Button>()
                    || widget.is::<gtk::MenuButton>()
                    || widget.is::<gtk::CheckButton>()
                    || widget.is::<gtk::DropDown>()
                    || widget.is::<gtk::ListBoxRow>()))
        {
            return true;
        }
        current = widget.parent();
    }
    false
}

pub(crate) fn handle_player_space(
    window: &impl IsA<gtk::Window>,
    latch: &RefCell<KeyPressLatch>,
    key: gdk::Key,
    modifiers: gdk::ModifierType,
    dispatch: impl FnOnce(),
) -> Option<glib::Propagation> {
    if !is_canonical_player_space(key, modifiers) {
        return None;
    }
    if latch.borrow().is_pressed() {
        return Some(glib::Propagation::Stop);
    }
    if focus_owns_space(window) {
        return Some(glib::Propagation::Proceed);
    }

    latch.borrow_mut().press();
    dispatch();
    Some(glib::Propagation::Stop)
}

fn connect_space_release(controller: &gtk::EventControllerKey, latch: Rc<RefCell<KeyPressLatch>>) {
    controller.connect_key_released(move |_, key, _, _| {
        if key == gdk::Key::space {
            latch.borrow_mut().release();
        }
    });
}

pub(crate) fn connect_companion_play_pause_space(
    window: &gtk::Window,
    state: Rc<RefCell<PlayerState>>,
) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let space_latch = Rc::new(RefCell::new(KeyPressLatch::default()));
    connect_space_release(&controller, Rc::clone(&space_latch));
    let shortcut_window = window.clone();
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        handle_player_space(&shortcut_window, &space_latch, key, modifiers, || {
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: keyboard-play-pause-dispatch context=settings");
            }
            toggle_play_pause(&state);
        })
        .unwrap_or(glib::Propagation::Proceed)
    });
    window.add_controller(controller);
}

pub(crate) fn connect_keyboard(
    window: &gtk::ApplicationWindow,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    chrome: Rc<ChromeVisibility>,
) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let space_latch = Rc::new(RefCell::new(KeyPressLatch::default()));
    connect_space_release(&controller, Rc::clone(&space_latch));
    let shortcut_window = window.clone();
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        if surface.widget().can_target() && surface.top_bar.command.is_active() {
            return glib::Propagation::Proceed;
        }
        if surface.widget().can_target()
            && surface.page.get() == IdlePage::Youtube
            && !modifiers.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SUPER_MASK
                    | gdk::ModifierType::ALT_MASK,
            )
        {
            if youtube_control_owns_key(&shortcut_window, key) {
                return glib::Propagation::Proceed;
            }
            if surface.youtube.key(key) {
                return glib::Propagation::Stop;
            }
        }
        if let Some(propagation) =
            handle_player_space(&shortcut_window, &space_latch, key, modifiers, || {
                chrome.show_for_activity();
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("interaction: keyboard-play-pause-dispatch context=player");
                }
                toggle_play_pause(&state);
                log_keyboard_interaction("play-pause");
            })
        {
            return propagation;
        }
        chrome.show_for_activity();

        let action = {
            let state = state.borrow();
            keyboard_action_for_event(&state.settings, key, modifiers)
        };

        match action {
            Some(ShortcutAction::PlayPause) => {
                toggle_play_pause(&state);
                log_keyboard_interaction("play-pause");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SeekBack) => {
                seek_relative_with_readout(&state, &status_toast, -5.0);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SeekForward) => {
                seek_relative_with_readout(&state, &status_toast, 5.0);
                log_keyboard_interaction("seek-forward");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::FrameForward) => {
                frame_step_with_readout(&state, &status_toast, true);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::FrameBack) => {
                frame_step_with_readout(&state, &status_toast, false);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::PreviousItem) => {
                navigate_playlist(&state, -1);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::NextItem) => {
                navigate_playlist(&state, 1);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::VolumeDown) => {
                adjust_volume(&state, &status_toast, -5.0);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::VolumeUp) => {
                adjust_volume(&state, &status_toast, 5.0);
                log_keyboard_interaction("volume-up");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::Mute) => {
                toggle_volume_mute(&state);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::OpenFile) => {
                open_media_dialog(
                    &shortcut_window,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
                glib::Propagation::Stop
            }
            Some(ShortcutAction::AddSubtitle) => {
                open_subtitle_dialog(&shortcut_window, Rc::clone(&state));
                glib::Propagation::Stop
            }
            Some(ShortcutAction::OpenUrl) => {
                open_url_dialog(
                    &shortcut_window,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
                glib::Propagation::Stop
            }
            Some(ShortcutAction::CloseMedia) => {
                let leave_now_playing =
                    should_leave_now_playing(surface.widget().can_target(), surface.page.get());
                let closed = close_current_media(&state, &status_toast);
                if leave_now_playing {
                    drop_parked_music_lane(&state);
                    surface.set_music_queue_open(false);
                    surface.show_music();
                }
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!(
                        "interaction: keyboard=close-media closed={closed} now_playing={leave_now_playing} focus={}",
                        keyboard_focus_label(&shortcut_window)
                    );
                }
                glib::Propagation::Stop
            }
            Some(ShortcutAction::CopyFrame) => {
                copy_frame_to_clipboard(&state, &status_toast);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SaveScreenshot) => {
                save_screenshot(&state, &status_toast, false);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::MediaInfo) => {
                open_media_info_window(&shortcut_window, &state, Rc::clone(&status_toast));
                glib::Propagation::Stop
            }
            Some(ShortcutAction::GoToTime) => {
                open_go_to_time_dialog(
                    &shortcut_window,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
                glib::Propagation::Stop
            }
            Some(ShortcutAction::AbLoop) => {
                toggle_ab_loop(&state, &status_toast);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitleDelayForward) => {
                adjust_subtitle_delay(&state, 0.05);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitleDelayBack) => {
                adjust_subtitle_delay(&state, -0.05);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitleSizeDown) => {
                adjust_subtitle_scale(&state, -0.1);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitleSizeUp) => {
                adjust_subtitle_scale(&state, 0.1);
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitlePreviousCue) => {
                with_mpv(&state, |mpv| mpv.seek_previous_subtitle_cue());
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SubtitleNextCue) => {
                with_mpv(&state, |mpv| mpv.seek_next_subtitle_cue());
                glib::Propagation::Stop
            }
            Some(ShortcutAction::Fullscreen) => {
                toggle_fullscreen(&shortcut_window, &state);
                log_keyboard_interaction("fullscreen");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::EscapeFullscreen) if shortcut_window.is_fullscreen() => {
                request_fullscreen(&shortcut_window, &state, false);
                log_fullscreen_video_geometry(
                    &shortcut_window,
                    &state,
                    "fullscreen-request-leave-escape",
                );
                shortcut_window.unfullscreen();
                glib::Propagation::Stop
            }
            Some(ShortcutAction::EscapeFullscreen) if restore_compact_mode(&shortcut_window) => {
                glib::Propagation::Stop
            }
            // Windowed, Escape steps back to the browse page the video was opened from.
            Some(ShortcutAction::EscapeFullscreen) if browse_from_video(&shortcut_window) => {
                log_keyboard_interaction("browse");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::EscapeFullscreen)
                if should_leave_now_playing(surface.widget().can_target(), surface.page.get()) =>
            {
                surface.set_music_queue_open(false);
                surface.show_music();
                glib::Propagation::Stop
            }
            Some(ShortcutAction::OpenSettings) => {
                open_settings_window(
                    &shortcut_window,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    window.add_controller(controller);
}

/// Names the widget holding keyboard focus for an interaction trace: its most
/// specific `okp-` style class (the last one added) when it has one, otherwise
/// its GTK type, or `none`. A
/// player shortcut is taken in the capture phase, before the focused widget
/// sees the key, so the trace shows which control it was taken past.
pub(crate) fn focus_label<'a>(
    type_name: &'a str,
    css_classes: impl IntoIterator<Item = &'a str>,
) -> &'a str {
    css_classes
        .into_iter()
        .filter(|class| class.starts_with("okp-"))
        .last()
        .unwrap_or(type_name)
}

fn keyboard_focus_label(window: &impl IsA<gtk::Window>) -> String {
    let Some(widget) = gtk::prelude::GtkWindowExt::focus(window) else {
        return "none".to_owned();
    };
    let classes = widget.css_classes();
    focus_label(
        widget.type_().name(),
        classes.iter().map(glib::GString::as_str),
    )
    .to_owned()
}

fn log_keyboard_interaction(action: &str) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!("interaction: keyboard={action}");
    }
}

/// Take the engine and the native render loop out of the player as the window closes, and say
/// so where it happens: a launch forwarded from now on, or a link whose check is still running,
/// waits for an engine instead of being applied to none.
pub(crate) fn detach_engine_for_close(
    state: &Rc<RefCell<PlayerState>>,
    launch_delivery: &LaunchDeliveryGate,
) -> (Option<Mpv>, Option<NativeRenderLoop>) {
    let detached = {
        let mut state = state.borrow_mut();
        (state.mpv.take(), state.native_render_loop.take())
    };
    launch_delivery.borrow_mut().mark_player_unavailable();
    detached
}

pub(crate) fn connect_progress_persistence(
    app: &gtk::Application,
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) {
    let timer_state = Rc::clone(&state);
    // Progress itself is saved by the session history on its own cadence (`refresh_history`
    // on every engine poll); this keeps the observed choices and the companion reporter.
    glib::timeout_add_local(Duration::from_secs(10), move || {
        record_observed_progress(&timer_state);
        glib::ControlFlow::Continue
    });

    let close_state = Rc::clone(&state);
    let close_app = app.clone();
    let close_started = Rc::new(Cell::new(false));
    window.connect_close_request(move |window| {
        if close_started.replace(true) {
            return glib::Propagation::Stop;
        }
        if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
            eprintln!("window close lifecycle: close-request");
        }
        close_state.borrow_mut().url_resolver.cancel();
        close_companion_windows(&close_state);
        save_current_progress(&close_state);
        // The last progress is on disk before the window goes (writer thread).
        let _ = history::report_history_events(close_state.borrow_mut().history.finish());
        shutdown_replay_cache(&close_state);
        let save_worker = shutdown_save_video(&close_state);
        // Unmap before any destroy-path libmpv work. After minimize + secondary
        // present (#518), a still-mapped shell can survive Alt+F4 while unrealize
        // joins render teardown — the candidate waiter then sees IsViewable forever.
        // Pull engine + native render loop out before hide/unrealize so GTK
        // cannot block this handler inside destroy_render_context / join.
        // Candidate headless-launch-smoke then saw an unmapped shell + live process.
        let (engine, render_loop) = detach_engine_for_close(&close_state, &launch_delivery);
        cancel_launch_deadline(&close_state);
        if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
            eprintln!("window close lifecycle: engine detached");
        }
        window.set_visible(false);
        if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
            eprintln!("window close lifecycle: window hidden");
        }
        let close_app = close_app.clone();
        let shutdown_app = close_app.clone();
        finish_after_save_shutdown(&shutdown_app, save_worker, move || {
            let shutdown_watchdog = AppShutdownWatchdog::arm();
            if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
                eprintln!("window close lifecycle: idle quit");
            }
            // Quit before any libmpv Drop. Mpv::drop can block in
            // terminate_destroy; doing that on the GTK thread starves
            // Application::quit and leaves a headless residual process. The
            // watchdog makes the process boundary finite even if native or
            // libmpv teardown stops responding.
            close_app.quit();
            if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
                eprintln!("window close lifecycle: quit requested");
            }
            if let Some(mut render_loop) = render_loop
                && !render_loop.stop_and_join()
            {
                eprintln!(
                    "Native render shutdown missed its deadline; exiting without unsafe teardown"
                );
                exit_without_destructors(0);
            }
            drop(engine);
            if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
                eprintln!("window close lifecycle: engine teardown complete");
            }
            drop(shutdown_watchdog);
        });
        glib::Propagation::Proceed
    });

    connect_termination_signals(window);
}

/// The termination signal that arrived, or 0. Written only by [`on_termination_signal`].
static TERMINATION_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_termination_signal(signal: libc::c_int) {
    // Async-signal-safe: an atomic swap, and `_exit` when a signal already arrived.
    if TERMINATION_SIGNAL.swap(signal, std::sync::atomic::Ordering::SeqCst) != 0 {
        // SAFETY: `_exit` is async-signal-safe and does not return.
        unsafe { libc::_exit(128 + signal) }
    }
}

/// A termination signal closes the window the way the user does (#1069). Session logout,
/// `kill` and Ctrl+C in a terminal end the process with `SIGTERM`, `SIGHUP` or `SIGINT`;
/// left to their default action they ended it at once, and the history write the writer
/// thread was still flushing (the end of file, the last progress) never reached the disk,
/// so a file watched to its end reopened near the end. Closing the window runs the close
/// path above, which waits for every handed-over write and then quits within the shutdown
/// deadline. A second signal while that runs ends the process at once.
///
/// The handler only records the signal; the main loop picks it up within 100 ms.
fn connect_termination_signals(window: &gtk::ApplicationWindow) {
    let handler = on_termination_signal as extern "C" fn(libc::c_int);
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only swaps an atomic and calls `_exit`, both
        // async-signal-safe.
        unsafe {
            libc::signal(signal, handler as libc::sighandler_t);
        }
    }
    let window = window.downgrade();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let signal = TERMINATION_SIGNAL.load(std::sync::atomic::Ordering::SeqCst);
        if signal == 0 {
            return glib::ControlFlow::Continue;
        }
        match window.upgrade() {
            Some(window) => {
                eprintln!(
                    "signal {signal}: closing the window (monotonic_ms={})",
                    crate::save_video::monotonic_millis()
                );
                window.close();
            }
            None => exit_without_destructors(128 + signal),
        }
        glib::ControlFlow::Break
    });
}

fn should_leave_now_playing(surface_visible: bool, page: IdlePage) -> bool {
    surface_visible && page == IdlePage::NowPlaying
}

fn drop_parked_music_lane(state: &Rc<RefCell<PlayerState>>) {
    let mut state = state.borrow_mut();
    if state.lanes.parked_lane() == Some(okp_core::media_lanes::MediaLane::Music) {
        state.lanes.drop_parked();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_media_from_now_playing_leaves_now_playing_and_clears_music_lane() {
        assert!(should_leave_now_playing(true, IdlePage::NowPlaying));
        assert!(!should_leave_now_playing(false, IdlePage::NowPlaying));
        assert!(!should_leave_now_playing(true, IdlePage::Music));

        let state = Rc::new(RefCell::new(PlayerState::default()));
        state
            .borrow_mut()
            .lanes
            .started(okp_core::media_lanes::MediaLane::Music, None);
        assert!(state.borrow().lanes.is_loaded());

        clear_loaded_media_state(&state);
        assert!(
            !state.borrow().lanes.is_loaded(),
            "closing media must mark the active lane unloaded so Now Playing clears immediately"
        );
    }

    #[test]
    fn a_shortcut_hint_names_the_key_that_is_bound_and_nothing_when_none_is() {
        let defaults = shortcuts::default_bindings();
        // Open File and Open URL are bare letters on Linux: a hint that said Ctrl+O would
        // name a chord the bindings do not hold.
        assert_eq!(shortcut_hint_in(&defaults, ShortcutAction::OpenFile), "O");
        assert_eq!(shortcut_hint_in(&defaults, ShortcutAction::OpenUrl), "U");
        assert_eq!(
            shortcut_hint_in(&defaults, ShortcutAction::OpenSettings),
            "Ctrl+,"
        );
        let without_open: Vec<ShortcutBinding> = defaults
            .into_iter()
            .filter(|binding| binding.action != ShortcutAction::OpenFile)
            .collect();
        assert_eq!(
            shortcut_hint_in(&without_open, ShortcutAction::OpenFile),
            ""
        );
        assert_eq!(
            shortcut_hint_in(&without_open, ShortcutAction::OpenUrl),
            "U"
        );
    }
}
