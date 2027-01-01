use super::*;

// Leave time for GTK and native teardown inside the eight-second close budget.
const QUEUE_SHUTDOWN_GRACE: Duration = Duration::from_secs(7);
const WINDOW_CLOSE_LIMIT: Duration = Duration::from_secs(8);
const APP_SHUTDOWN_DEADLINE: Duration = Duration::from_secs(2);

struct AppShutdownWatchdog {
    cancel: Option<mpsc::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl AppShutdownWatchdog {
    fn arm(limit: Duration) -> Self {
        let (cancel, cancellation) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("okp-app-shutdown-watchdog".to_owned())
            .spawn(move || {
                if cancellation.recv_timeout(limit).is_err() {
                    eprintln!("Application shutdown exceeded the {limit:?} deadline; exiting now");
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

/// The key press behind a controller's current event, read through the active layout.
pub(crate) fn key_press(
    controller: &gtk::EventControllerKey,
    key: gdk::Key,
    keycode: u32,
    modifiers: gdk::ModifierType,
) -> KeyPress {
    let display = controller.widget().map(|widget| widget.display());
    let layout = controller.group() as i32;
    key_press_in_layout(key, keycode, modifiers, |keycode, modifiers| {
        let (key, ..) = display
            .as_ref()?
            .translate_key(keycode, modifiers, layout)?;
        Some(key)
    })
}

thread_local! {
    /// One keyboard, one held key: the window a key opens or closes gets its repeats.
    static HELD_KEY: Cell<HeldKey> = Cell::default();
}

/// Whether a press repeats the key already held, in whichever window it went down.
pub(crate) fn key_repeats(controller: &gtk::EventControllerKey, keycode: u32) -> bool {
    let mut held = HELD_KEY.get();
    let repeats = held.press(keycode, controller.current_event_time());
    HELD_KEY.set(held);
    repeats
}

/// Tell [`key_repeats`] about the keys let go in the controller's window.
pub(crate) fn track_key_release(controller: &gtk::EventControllerKey) {
    controller.connect_key_released(|_, _, keycode, _| {
        let mut held = HELD_KEY.get();
        held.release(keycode);
        HELD_KEY.set(held);
    });
}

/// [`key_press`] over a layout given as what each of its keys types with some modifiers.
pub(crate) fn key_press_in_layout(
    key: gdk::Key,
    keycode: u32,
    modifiers: gdk::ModifierType,
    typed: impl Fn(u32, gdk::ModifierType) -> Option<gdk::Key>,
) -> KeyPress {
    let name = |key: gdk::Key| key.to_lower().name().map(String::from);
    let shift = gdk::ModifierType::SHIFT_MASK;
    let none = gdk::ModifierType::empty();
    // AltGr picks other symbols, and GDK does not report it: only a symbol Shift alone
    // types is a shifted form of the key.
    let shifted = modifiers.contains(shift)
        && typed(keycode, shift).is_some_and(|typed| typed.to_lower() == key.to_lower());
    KeyPress {
        symbol: name(key),
        unshifted: typed(keycode, none).filter(|_| shifted).and_then(name),
        us_key: us_key_for_layout(
            typed(US_A_KEYCODE, none).and_then(|letter| letter.to_unicode()),
            keycode,
        ),
        modifiers: shortcut_modifiers_from_event(modifiers),
    }
}

/// The bindings a key press is matched against: the user's own, or the defaults when their
/// text cannot be read.
pub(crate) fn active_shortcut_bindings(settings: &settings::SettingsStore) -> Vec<ShortcutBinding> {
    resolved_shortcut_bindings(settings).unwrap_or_else(|error| {
        eprintln!(
            "Ignoring custom keybindings at line {}: {}",
            error.line, error.message
        );
        shortcuts::default_bindings()
    })
}

pub(crate) fn is_canonical_player_space(key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
    key == gdk::Key::space
        && shortcut_modifiers_from_event(modifiers) == ShortcutModifiers::default()
}

fn focus_owns_text_input(window: &impl IsA<gtk::Window>) -> bool {
    // A field inside a closed popover can keep the window's focus, but nobody is typing there.
    let mut current = gtk::prelude::GtkWindowExt::focus(window).filter(|focus| focus.is_mapped());
    while let Some(widget) = current {
        if widget.has_css_class("is-capturing") {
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

fn should_block_player_shortcuts(command_bar_active: bool, text_input_focused: bool) -> bool {
    command_bar_active || text_input_focused
}

pub(crate) fn focus_owns_space(window: &impl IsA<gtk::Window>) -> bool {
    if focus_owns_text_input(window) {
        return true;
    }
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        if widget.has_css_class("okp-status-toast-path") && widget.is_mapped() {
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

fn is_plain_return(key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
    matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
        && shortcut_modifiers_from_event(modifiers) == ShortcutModifiers::default()
}

/// Return, unless the viewer has given it something else to do.
fn is_free_return(
    key: gdk::Key,
    modifiers: gdk::ModifierType,
    shortcut: Option<&ShortcutMatch>,
) -> bool {
    shortcut.is_none() && is_plain_return(key, modifiers)
}

/// Return belongs to the field, the menu, the list or the link that has the focus. A button has it
/// only when the viewer sees it there: after a click the focus stays on it unseen.
fn focus_owns_return(window: &impl IsA<gtk::Window>, controls_shown: bool) -> bool {
    if focus_owns_space(window) {
        return true;
    }
    let focus = gtk::prelude::GtkWindowExt::focus(window).filter(|focus| focus.is_mapped());
    let seen = controls_shown && window.as_ref().gets_focus_visible();
    std::iter::successors(focus, gtk::Widget::parent).any(|widget| {
        widget.is::<gtk::Popover>()
            || widget.is::<gtk::DropDown>()
            || widget.is::<gtk::ListBoxRow>()
            || seen && (widget.is::<gtk::Button>() || widget.is::<gtk::MenuButton>())
    })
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
    skip_intro: Rc<crate::skip_intro::SkipIntro>,
) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let space_latch = Rc::new(RefCell::new(KeyPressLatch::default()));
    connect_space_release(&controller, Rc::clone(&space_latch));
    track_key_release(&controller);
    let shortcut_window = window.clone();
    controller.connect_key_pressed(move |controller, key, keycode, modifiers| {
        let repeats = key_repeats(controller, keycode);
        if should_block_player_shortcuts(
            surface.widget().can_target() && surface.top_bar.command.is_active(),
            focus_owns_text_input(&shortcut_window),
        ) {
            return glib::Propagation::Proceed;
        }
        let press = key_press(controller, key, keycode, modifiers);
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
            if surface.youtube.key(key, press.us_key) {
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
        let bindings = active_shortcut_bindings(&state.borrow().settings);
        let shortcut = press.shortcut(&bindings, repeats);
        // The controls stay hidden.
        if !repeats
            && is_free_return(key, modifiers, shortcut.as_ref())
            && !focus_owns_return(&shortcut_window, chrome.is_revealed())
            && skip_intro.press()
        {
            return glib::Propagation::Stop;
        }
        chrome.show_for_activity();

        let action = match shortcut {
            Some(ShortcutMatch::Run(action)) => Some(action),
            Some(ShortcutMatch::HeldRepeat) => return glib::Propagation::Stop,
            None => None,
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
            Some(ShortcutAction::SpeedUp) => {
                step_playback_speed(&state, &status_toast, true);
                log_keyboard_interaction("speed-up");
                glib::Propagation::Stop
            }
            Some(ShortcutAction::SpeedDown) => {
                step_playback_speed(&state, &status_toast, false);
                log_keyboard_interaction("speed-down");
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
                open_url_dialog(&shortcut_window, Rc::clone(&state));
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

#[derive(Default)]
pub(crate) struct WindowClose {
    pub(crate) started: Cell<bool>,
    pub(crate) explicit_open: Cell<bool>,
}

pub(crate) fn connect_progress_persistence(
    app: &gtk::Application,
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    launch_delivery: LaunchDeliveryGate,
) -> Rc<WindowClose> {
    let timer_state = Rc::clone(&state);
    // Progress itself is saved by the session history on its own cadence (`refresh_history`
    // on every engine poll); this keeps the observed choices and the companion reporter.
    glib::timeout_add_local(Duration::from_secs(10), move || {
        record_observed_progress(&timer_state);
        glib::ControlFlow::Continue
    });

    let close_state = Rc::clone(&state);
    let close_app = app.clone();
    let close_started = Rc::new(WindowClose::default());
    let closing = Rc::clone(&close_started);
    window.connect_close_request(move |window| {
        // A logout or `kill` does not wait for an answer.
        let terminated = TERMINATION_SIGNAL.load(std::sync::atomic::Ordering::SeqCst) != 0;
        if !close_started.started.get() && !terminated {
            let player = window.downgrade();
            if asks_about_mpv_conf_edits(&close_state, move || {
                if let Some(player) = player.upgrade() {
                    player.close();
                }
            }) {
                return glib::Propagation::Stop;
            }
        }
        if close_started.started.replace(true) {
            return glib::Propagation::Stop;
        }
        if env::var_os("OKP_DEBUG_WINDOW_FIT").is_some() {
            eprintln!("window close lifecycle: close-request");
        }
        let queue_deadline = Instant::now() + QUEUE_SHUTDOWN_GRACE;
        let close_watchdog = AppShutdownWatchdog::arm(WINDOW_CLOSE_LIMIT);
        close_state.borrow_mut().url_resolver.cancel();
        close_state.borrow_mut().remote.shut_down();
        close_companion_windows(&close_state);
        save_current_progress(&close_state);
        save_settings_now(&mut close_state.borrow_mut());
        let queue_worker =
            crate::queue_resume::flush_queue_for_next_start(&close_state, queue_deadline);
        // The last progress is on disk before the window goes (writer thread).
        let _ = history::report_history_events(close_state.borrow_mut().history.finish());
        shutdown_replay_cache(&close_state);
        let save_worker = shutdown_save_video(&close_state);
        let karaoke_worker = close_state
            .borrow_mut()
            .karaoke
            .shutdown_detached(crate::save_video::SHUTDOWN_GRACE);
        let scribe_worker = shutdown_scribe_send(&close_state);
        let trash_worker = crate::history_actions::finish_trash(&close_state);
        let default_worker = crate::integration::finish_making_default();
        // The place in a Jellyfin film is saved within the same grace period (#1584).
        let library = close_state.borrow().library.upgrade();
        let viewing_worker = library.and_then(|library| library.finish_viewing());
        // All of them finish within the one grace period below.
        let workers: Vec<_> = [
            save_worker,
            karaoke_worker,
            scribe_worker,
            trash_worker,
            default_worker,
            viewing_worker,
        ]
        .into_iter()
        .flatten()
        .collect();
        let cleanup = match workers.len() {
            0 | 1 => workers.into_iter().next(),
            _ => Some(std::thread::spawn(move || {
                for worker in workers {
                    let _ = worker.join();
                }
            })),
        };
        // Unmap before any destroy-path libmpv work. After minimize + secondary
        // present (#518), a still-mapped shell can survive Alt+F4 while unrealize
        // joins render teardown — the candidate waiter then sees IsViewable forever.
        // Pull engine + native render loop out before hide/unrealize so GTK
        // cannot block this handler inside destroy_render_context / join.
        // Candidate headless-launch-smoke then saw an unmapped shell + live process.
        let (engine, render_loop) = detach_engine_for_close(&close_state, &launch_delivery);
        // The state outlives the main loop, so nothing else deletes these files.
        close_state.borrow_mut().server_subtitles.clear();
        close_state.borrow_mut().parked_subtitles = None;
        // It lives until the wait below is over, and nobody is to hear a player without a window.
        // The place, the queue and the viewer's own pause are saved by now.
        if let Some(engine) = &engine
            && let Err(error) = engine.set_paused(true)
        {
            eprintln!("Could not pause the engine at the close: {error}");
        }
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
        let closing = Rc::clone(&close_started);
        crate::save_video::finish_after_close(
            &shutdown_app,
            cleanup,
            queue_worker,
            queue_deadline,
            closing,
            move || {
                let shutdown_watchdog = AppShutdownWatchdog::arm(APP_SHUTDOWN_DEADLINE);
                // A decoder may have started another one, which would outlive the player.
                crate::thumbnails::suspend_poster_generation();
                crate::integration::end_tools();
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
                drop(close_watchdog);
            },
        );
        glib::Propagation::Proceed
    });

    connect_termination_signals(window);
    closing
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
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn return_is_left_to_a_field_a_list_and_a_button_that_the_viewer_sees_focused() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::Window::new();
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let (entry, button) = (gtk::Entry::new(), gtk::Button::with_label("Play"));
            let (list, row) = (gtk::ListBox::new(), gtk::ListBoxRow::new());
            list.append(&row);
            page.append(&entry);
            page.append(&button);
            page.append(&list);
            window.set_child(Some(&page));
            window.present();
            crate::tests::settle_main_loop(20);
            let owns = |widget: &gtk::Widget, seen: bool, controls: bool| {
                gtk::prelude::GtkWindowExt::set_focus(&window, Some(widget));
                window.set_focus_visible(seen);
                focus_owns_return(&window, controls)
            };
            let (entry, row, button) = (entry.upcast(), row.upcast(), button.upcast());
            assert!(owns(&entry, false, false));
            assert!(owns(&row, false, false));
            assert!(owns(&button, true, true));
            assert!(!owns(&button, false, true), "a click left the focus there");
            assert!(!owns(&button, true, false), "the controls are hidden");
            gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
            assert!(!focus_owns_return(&window, true));
            window.destroy();
        });
    }

    #[test]
    fn return_that_the_viewer_has_bound_is_not_for_skip_intro() {
        let none = gdk::ModifierType::empty();
        let free = |config: &str, modifiers: gdk::ModifierType| {
            let bindings = active_shortcut_bindings(&settings_with(config));
            let key = gdk::Key::Return;
            let press = key_press_in_layout(key, 36, modifiers, |_, _| Some(key));
            is_free_return(key, modifiers, press.shortcut(&bindings, false).as_ref())
        };
        assert!(free("", none));
        assert!(!free("", gdk::ModifierType::SHIFT_MASK));
        assert!(!free("fullscreen=Return", none), "the viewer's own key");
        assert!(free("fullscreen=F", none));
    }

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

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn closing_the_player_asks_about_an_edited_mpv_conf() {
        use crate::mpv_conf_edit::edited::{EDITED, Player, QUESTION, SAVED};
        crate::tests::on_gtk_thread(|| {
            let connected = || {
                let player = Player::new();
                connect_progress_persistence(
                    &player.app,
                    &player.window,
                    Rc::clone(&player.state),
                    Rc::default(),
                );
                player
            };
            let player = connected();
            player.window.close();
            assert!(player.window.is_visible(), "closed without a question");
            player.answer("Cancel");
            assert!(player.window.is_visible());
            assert_eq!(
                (player.text().as_str(), player.on_disk().as_str()),
                (EDITED, SAVED)
            );

            // A desktop that quits the player closes both windows, in any order.
            player.settings.close();
            player.window.close();
            player.settings.close();
            player.answer("Save");
            assert!(!player.window.is_visible());
            assert_eq!(player.on_disk(), EDITED);
            crate::tests::settle_main_loop(20); // the shutdown ends

            // The end of the session does not wait for an answer.
            let player = connected();
            save_volume_setting(&player.state, 33.0); // and the volume has not rested yet
            TERMINATION_SIGNAL.store(libc::SIGTERM, std::sync::atomic::Ordering::SeqCst);
            player.window.close();
            TERMINATION_SIGNAL.store(0, std::sync::atomic::Ordering::SeqCst);
            assert!(!player.window.is_visible());
            assert!(open_question(QUESTION).is_none());
            assert_eq!(player.on_disk(), SAVED);
            let path = player.state.borrow().settings.path().to_owned();
            assert_eq!(settings::SettingsStore::open_at(path).volume(), 33.0);
            crate::tests::settle_main_loop(20);
        });
    }

    /// What GDK types for each key, plain and with Shift, in the US, Russian and Hebrew
    /// layouts: `gdk_display_translate_key` on X11 with `setxkbmap us,ru,il`.
    const LAYOUTS: &str = "
        10 1/exclam 1/exclam 1/exclam
        11 2/at 2/quotedbl 2/at
        12 3/numbersign 3/numerosign 3/numbersign
        13 4/dollar 4/semicolon 4/dollar
        14 5/percent 5/percent 5/percent
        15 6/asciicircum 6/colon 6/asciicircum
        16 7/ampersand 7/question 7/ampersand
        17 8/asterisk 8/asterisk 8/asterisk
        18 9/parenleft 9/parenleft 9/parenright
        19 0/parenright 0/parenright 0/parenleft
        20 minus/underscore minus/underscore minus/underscore
        21 equal/plus equal/plus equal/plus
        24 q/Q Cyrillic_shorti/Cyrillic_SHORTI slash/Q
        25 w/W Cyrillic_tse/Cyrillic_TSE apostrophe/W
        26 e/E Cyrillic_u/Cyrillic_U hebrew_kuf/E
        27 r/R Cyrillic_ka/Cyrillic_KA hebrew_resh/R
        28 t/T Cyrillic_ie/Cyrillic_IE hebrew_aleph/T
        29 y/Y Cyrillic_en/Cyrillic_EN hebrew_tet/Y
        30 u/U Cyrillic_ghe/Cyrillic_GHE hebrew_waw/U
        31 i/I Cyrillic_sha/Cyrillic_SHA hebrew_finalnun/I
        32 o/O Cyrillic_shcha/Cyrillic_SHCHA hebrew_finalmem/O
        33 p/P Cyrillic_ze/Cyrillic_ZE hebrew_pe/P
        34 bracketleft/braceleft Cyrillic_ha/Cyrillic_HA bracketright/braceright
        35 bracketright/braceright Cyrillic_hardsign/Cyrillic_HARDSIGN bracketleft/braceleft
        38 a/A Cyrillic_ef/Cyrillic_EF hebrew_shin/A
        39 s/S Cyrillic_yeru/Cyrillic_YERU hebrew_dalet/S
        40 d/D Cyrillic_ve/Cyrillic_VE hebrew_gimel/D
        41 f/F Cyrillic_a/Cyrillic_A hebrew_kaph/F
        42 g/G Cyrillic_pe/Cyrillic_PE hebrew_ayin/G
        43 h/H Cyrillic_er/Cyrillic_ER hebrew_yod/H
        44 j/J Cyrillic_o/Cyrillic_O hebrew_chet/J
        45 k/K Cyrillic_el/Cyrillic_EL hebrew_lamed/K
        46 l/L Cyrillic_de/Cyrillic_DE hebrew_finalkaph/L
        47 semicolon/colon Cyrillic_zhe/Cyrillic_ZHE hebrew_finalpe/colon
        48 apostrophe/quotedbl Cyrillic_e/Cyrillic_E comma/quotedbl
        49 grave/asciitilde Cyrillic_io/Cyrillic_IO semicolon/asciitilde
        51 backslash/bar backslash/slash backslash/bar
        52 z/Z Cyrillic_ya/Cyrillic_YA hebrew_zain/Z
        53 x/X Cyrillic_che/Cyrillic_CHE hebrew_samech/X
        54 c/C Cyrillic_es/Cyrillic_ES hebrew_bet/C
        55 v/V Cyrillic_em/Cyrillic_EM hebrew_he/V
        56 b/B Cyrillic_i/Cyrillic_I hebrew_nun/B
        57 n/N Cyrillic_te/Cyrillic_TE hebrew_mem/N
        58 m/M Cyrillic_softsign/Cyrillic_SOFTSIGN hebrew_zade/M
        59 comma/less Cyrillic_be/Cyrillic_BE hebrew_taf/greater
        60 period/greater Cyrillic_yu/Cyrillic_YU hebrew_finalzade/less
        61 slash/question period/comma period/question
        9 Escape/Escape Escape/Escape Escape/Escape
        65 space/space space/space space/space
        111 Up/Up Up/Up Up/Up
        112 Page_Up/Page_Up Page_Up/Page_Up Page_Up/Page_Up
        113 Left/Left Left/Left Left/Left
        114 Right/Right Right/Right Right/Right
        116 Down/Down Down/Down Down/Down
        117 Page_Down/Page_Down Page_Down/Page_Down Page_Down/Page_Down
    ";
    const LAYOUT_NAMES: [&str; 3] = ["us", "ru", "il"];

    /// The keys of one recorded layout: key code, plain symbol and symbol with Shift.
    fn layout_keys(layout: usize) -> Vec<(u32, gdk::Key, gdk::Key)> {
        let key = |name| gdk::Key::from_name(name).expect("GDK knows the recorded name");
        LAYOUTS
            .trim()
            .lines()
            .map(|line| {
                let mut columns = line.split_whitespace();
                let keycode = columns.next().unwrap().parse().unwrap();
                let (plain, shifted) = columns.nth(layout).unwrap().split_once('/').unwrap();
                (keycode, key(plain), key(shifted))
            })
            .collect()
    }

    /// The event GDK reports for a key of a recorded layout, read the way a controller does.
    fn pressed(layout: usize, keycode: u32, modifiers: gdk::ModifierType) -> KeyPress {
        let keys = layout_keys(layout);
        let typed = |keycode, modifiers: gdk::ModifierType| {
            let (_, plain, shifted) = keys.iter().find(|(code, ..)| *code == keycode)?;
            Some(if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                *shifted
            } else {
                *plain
            })
        };
        let key = typed(keycode, modifiers).expect("the key is in the recorded layout");
        // Caps Lock swaps the case of a letter and leaves Shift out of the event.
        let key = match (
            modifiers.contains(gdk::ModifierType::LOCK_MASK),
            modifiers.contains(gdk::ModifierType::SHIFT_MASK),
        ) {
            (true, true) => key.to_lower(),
            (true, false) => key.to_upper(),
            (false, _) => key,
        };
        key_press_in_layout(key, keycode, modifiers, typed)
    }

    /// The key code and modifiers that press a chord on a US keyboard.
    fn us_chord(chord: &ShortcutChord) -> (u32, gdk::ModifierType) {
        let (keycode, ..) = layout_keys(0)
            .into_iter()
            .find(|(_, plain, _)| plain.name().as_deref() == Some(chord.key()))
            .unwrap_or_else(|| panic!("no key types {} without a modifier", chord.label()));
        let held = chord.modifiers();
        let mut modifiers = gdk::ModifierType::empty();
        modifiers.set(gdk::ModifierType::CONTROL_MASK, held.ctrl);
        modifiers.set(gdk::ModifierType::ALT_MASK, held.alt);
        modifiers.set(gdk::ModifierType::SHIFT_MASK, held.shift);
        (keycode, modifiers)
    }

    fn settings_with(keybindings: &str) -> settings::SettingsStore {
        let root = okp_test_fixtures::unique_temp_dir("okp-shortcuts");
        let mut settings = settings::SettingsStore::open_at(root.path().join("settings.json"));
        settings.set_raw_keybindings_config(keybindings);
        settings
    }

    #[test]
    fn every_default_shortcut_runs_from_its_key_in_every_layout() {
        let defaults = active_shortcut_bindings(&settings_with(""));
        assert_eq!(defaults.len(), shortcuts::SHORTCUT_ACTIONS.len());
        for (layout, name) in LAYOUT_NAMES.iter().enumerate() {
            for binding in &defaults {
                let (keycode, modifiers) = us_chord(&binding.chord);
                for lock in [gdk::ModifierType::empty(), gdk::ModifierType::LOCK_MASK] {
                    assert_eq!(
                        pressed(layout, keycode, modifiers | lock).action(&defaults),
                        Some(binding.action),
                        "{} ({}) in the {name} layout with {lock:?}",
                        binding.action.id(),
                        binding.chord.label()
                    );
                }
            }
        }
    }

    #[test]
    fn a_shortcut_recorded_in_one_layout_runs_in_every_layout() {
        let mut recorded = 0;
        for (recording, recorded_in) in LAYOUT_NAMES.iter().enumerate() {
            for (keycode, ..) in layout_keys(recording) {
                for modifiers in [
                    gdk::ModifierType::empty(),
                    gdk::ModifierType::SHIFT_MASK,
                    gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                ] {
                    let chord = pressed(recording, keycode, modifiers).chord().unwrap();
                    let settings = settings_with(&format!("mute={}", chord.label()));
                    let Ok(bindings) = resolved_shortcut_bindings(&settings) else {
                        // A default owns the chord, and the editor reports the conflict.
                        continue;
                    };
                    recorded += 1;
                    for (layout, pressed_in) in LAYOUT_NAMES.iter().enumerate() {
                        assert_eq!(
                            pressed(layout, keycode, modifiers).action(&bindings),
                            Some(ShortcutAction::Mute),
                            "{} recorded in {recorded_in} and pressed in {pressed_in}",
                            chord.label()
                        );
                    }
                }
            }
        }
        assert!(recorded > 300, "{recorded} chords were free to record");
    }

    #[test]
    fn the_settings_editor_records_the_key_and_not_the_symbol_it_types() {
        let shift = gdk::ModifierType::SHIFT_MASK;
        let none = gdk::ModifierType::empty();
        for (layout, keycode, modifiers, label) in [
            (0, 60, shift, "Shift+."),
            (0, 59, shift, "Shift+,"),
            (0, 11, shift, "Shift+2"),
            (0, 61, shift, "Shift+slash"),
            (1, 11, shift, "Shift+2"),
            (1, 38, none, "A"),
            (1, 60, shift, "Shift+."),
            (2, 60, shift, "Shift+."),
            (2, 34, none, "["),
        ] {
            let chord = pressed(layout, keycode, modifiers).chord().unwrap();
            assert_eq!(chord.label(), label, "key {keycode} in layout {layout}");
        }
    }

    #[test]
    fn a_latin_layout_keeps_its_own_letters_and_altgr_symbols() {
        // German: Y and Z trade places, and AltGr+7 types a brace.
        let german = |keycode, modifiers: gdk::ModifierType| {
            Some(match (keycode, modifiers.is_empty()) {
                (US_A_KEYCODE, _) => gdk::Key::a,
                (29, _) => gdk::Key::z,
                (52, _) => gdk::Key::y,
                (34, _) => gdk::Key::udiaeresis,
                (16, true) => gdk::Key::_7,
                (16, false) => gdk::Key::slash,
                _ => return None,
            })
        };
        let none = gdk::ModifierType::empty();
        let press = |key, keycode, modifiers| key_press_in_layout(key, keycode, modifiers, german);
        let defaults = active_shortcut_bindings(&settings_with(""));
        assert_eq!(
            press(gdk::Key::z, 29, none).action(&defaults),
            Some(ShortcutAction::SubtitleDelayForward)
        );
        assert_eq!(press(gdk::Key::y, 52, none).action(&defaults), None);
        assert_eq!(
            press(gdk::Key::udiaeresis, 34, none).action(&defaults),
            None
        );

        let on_seven = active_shortcut_bindings(&settings_with("mute=7\nmute=Shift+7"));
        let shift = gdk::ModifierType::SHIFT_MASK;
        for (key, modifiers, action) in [
            (gdk::Key::_7, none, Some(ShortcutAction::Mute)),
            (gdk::Key::slash, shift, Some(ShortcutAction::Mute)),
            (gdk::Key::braceleft, none, None),
            (gdk::Key::braceleft, shift, None),
        ] {
            assert_eq!(
                press(key, 16, modifiers).action(&on_seven),
                action,
                "{key:?} with {modifiers:?}"
            );
        }
    }

    #[test]
    fn stepped_playback_speed_steps_through_presets_and_clamps_at_bounds() {
        assert_eq!(stepped_playback_speed(0.5, true), Some(0.75));
        assert_eq!(stepped_playback_speed(0.75, true), Some(1.0));
        assert_eq!(stepped_playback_speed(1.0, true), Some(1.25));
        assert_eq!(stepped_playback_speed(1.25, true), Some(1.5));
        assert_eq!(stepped_playback_speed(1.5, true), Some(2.0));
        assert_eq!(stepped_playback_speed(2.0, true), None);

        assert_eq!(stepped_playback_speed(2.0, false), Some(1.5));
        assert_eq!(stepped_playback_speed(1.5, false), Some(1.25));
        assert_eq!(stepped_playback_speed(1.25, false), Some(1.0));
        assert_eq!(stepped_playback_speed(1.0, false), Some(0.75));
        assert_eq!(stepped_playback_speed(0.75, false), Some(0.5));
        assert_eq!(stepped_playback_speed(0.5, false), None);

        // Intermediate custom speed steps cleanly to the adjacent preset.
        assert_eq!(stepped_playback_speed(1.1, true), Some(1.25));
        assert_eq!(stepped_playback_speed(1.1, false), Some(1.0));
    }

    #[test]
    fn player_shortcuts_are_blocked_when_text_input_or_command_bar_is_active() {
        assert!(should_block_player_shortcuts(true, false));
        assert!(should_block_player_shortcuts(false, true));
        assert!(should_block_player_shortcuts(true, true));
        assert!(!should_block_player_shortcuts(false, false));
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_key_held_across_two_windows_repeats_until_either_sees_it_go_up() {
        crate::tests::on_gtk_thread(|| {
            use glib::translate::IntoGlib;
            let i = 31_u32;
            let [player, media_info] = [(); 2].map(|()| {
                let controller = gtk::EventControllerKey::new();
                track_key_release(&controller);
                controller
            });
            assert!(!key_repeats(&player, i));
            assert!(
                key_repeats(&media_info, i),
                "the window the key opened gets its repeats"
            );
            media_info.emit_by_name::<()>(
                "key-released",
                &[&gdk::Key::i.into_glib(), &i, &gdk::ModifierType::empty()],
            );
            assert!(!key_repeats(&player, i), "a new press after the release");
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn focus_owns_text_input_blocks_shortcuts_in_entries() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::Window::new();
            let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let entry = gtk::Entry::new();
            let search = gtk::SearchEntry::new();
            let text_view = gtk::TextView::new();
            let button = gtk::Button::with_label("Play");
            container.append(&entry);
            container.append(&search);
            container.append(&text_view);
            container.append(&button);
            window.set_child(Some(&container));
            window.present();

            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&entry));
            assert!(focus_owns_text_input(&window));
            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&search));
            assert!(focus_owns_text_input(&window));
            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&text_view));
            assert!(focus_owns_text_input(&window));
            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&button));
            assert!(!focus_owns_text_input(&window));
            gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
            assert!(!focus_owns_text_input(&window));

            window.close();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn space_in_a_settings_window_pauses_before_the_focused_button_sees_it() {
        crate::tests::on_gtk_thread(|| {
            use glib::translate::IntoGlib;
            let state = Rc::new(RefCell::new(PlayerState {
                mpv: Some(Mpv::new().expect("libmpv is required")),
                ..PlayerState::default()
            }));
            let paused = || {
                crate::tests::settle_main_loop(15);
                let state = state.borrow();
                state.mpv.as_ref().unwrap().playback_state().unwrap().paused
            };
            let window = gtk::Window::new();
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let button = gtk::Button::with_label("Check for updates");
            let recorder = gtk::Button::with_label("Press a key");
            recorder.add_css_class("is-capturing");
            content.append(&button);
            content.append(&recorder);
            window.set_child(Some(&content));
            let gtk_own = window.observe_controllers().n_items();
            connect_companion_play_pause_space(&window, Rc::clone(&state));
            let controllers = window.observe_controllers();
            assert_eq!(controllers.n_items(), gtk_own + 1);
            let keys = (0..controllers.n_items())
                .filter_map(|index| controllers.item(index).and_downcast())
                .find(|keys: &gtk::EventControllerKey| {
                    keys.propagation_phase() == gtk::PropagationPhase::Capture
                })
                .expect("the window hears a key before its buttons do");
            let none = gdk::ModifierType::empty();
            let space = gdk::Key::space.into_glib();
            let press = || keys.emit_by_name::<bool>("key-pressed", &[&space, &65_u32, &none]);
            let release = || keys.emit_by_name::<()>("key-released", &[&space, &65_u32, &none]);
            window.present();
            let before = paused();

            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&button));
            assert!(press(), "the button must not be pressed as well");
            assert!(press(), "nor by the repeats of a held key");
            assert_eq!(paused(), !before, "a held Space pauses once");
            release();
            assert!(press());
            assert_eq!(paused(), before, "the next press resumes");
            release();

            gtk::prelude::GtkWindowExt::set_focus(&window, Some(&recorder));
            assert!(!press(), "a field recording a shortcut takes the Space");
            assert_eq!(paused(), before);
            window.destroy();
        });
    }
}
