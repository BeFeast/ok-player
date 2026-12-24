use super::*;
use okp_core::history_format::HistoryStateKind;
use okp_core::recents_shelf::HistoryItem;
use okp_core::update_lifecycle::VersionClaim;
use okp_test_fixtures::unique_temp_dir;

mod first_minutes;
mod history_in_place;
mod home_scroll;
mod karaoke;
mod queue_resume;
mod resting_pointer;
mod seek_hover_storyboard;
mod stream_refusal;
mod youtube_media_info;
mod youtube_playlist;
mod youtube_ttff;
mod ytdlp_error;

fn local_item(path: &str) -> PlaylistItem {
    PlaylistItem::Local(PathBuf::from(path))
}

fn url_item(url: &str) -> PlaylistItem {
    PlaylistItem::Url(url.to_owned())
}

fn write_jpeg_header(path: &Path) {
    fs::write(path, b"\xff\xd8\xffok-player").expect("test jpeg header should be written");
}

fn write_png_header(path: &Path) {
    fs::write(path, b"\x89PNG\r\n\x1a\nokp!").expect("test png header should be written");
}

#[test]
fn renderer_environment_is_selected_before_gtk_initialization() {
    let source = include_str!("main.rs");
    let renderer = source
        .find("configure_linux_renderer_environment();")
        .expect("main should configure rendering");
    let gtk = source
        .find("VelopackApp::build()")
        .expect("main should initialize Velopack and GTK");

    assert!(renderer < gtk);
}

#[test]
fn native_wayland_screenshots_use_libmpv_advanced_control() {
    let bridge = include_str!("mpv_bridge.rs");

    assert!(bridge.contains("mpv.create_render_context(native_wayland_display, true)"));
    assert!(bridge.contains("mpv.create_render_context(native_wayland_display, false)"));
}

#[test]
fn file_association_launches_present_before_media_delivery() {
    let window = include_str!("window.rs");
    let build = window
        .split("pub(crate) fn build_window")
        .nth(1)
        .and_then(|source| source.split("pub(crate) enum VideoHost").next())
        .expect("build_window source");
    let map_hook = build
        .find("window.connect_map")
        .expect("startup map hook should be installed");
    let player_hook = build
        .find("connect_mpv(&video_host")
        .expect("player readiness hook should be installed");
    let present = build
        .find("window.present();")
        .expect("startup should present the GTK window");
    assert!(map_hook < present);
    assert!(player_hook < present);
    assert!(build.contains("LaunchDelivery::with_startup"));
    assert!(!build.contains("defer_initial_map"));
    assert!(!window.contains("set_opacity(0.0)"));

    let secondary = window
        .split("pub(crate) fn open_runtime_launch_args")
        .nth(1)
        .expect("secondary launch handler");
    let present = secondary.find("runtime.window.present();").unwrap();
    let load = secondary.find("deliver_launch_request").unwrap();
    assert!(
        present < load,
        "secondary launches must present before loading"
    );

    let bridge = include_str!("mpv_bridge.rs");
    assert!(bridge.contains("mark_startup_window_mapped"));
    assert!(bridge.contains("mark_startup_player_ready"));
    assert!(bridge.contains("delivering after map and player readiness"));
}

#[test]
fn initial_fit_waits_for_the_current_monitor_but_not_optional_bounds() {
    let bridge = include_str!("mpv_bridge.rs");
    let poll = bridge
        .split("pub(crate) fn connect_state_poll")
        .nth(1)
        .and_then(|source| source.split("drain_screenshot_jobs").next())
        .expect("initial fit state-poll source");
    let availability = poll
        .find("player_window_fit_area_available")
        .expect("monitor workarea gate");
    let consumption = poll
        .find("take_initial_window_fit")
        .expect("one-shot fit consumption");
    assert!(availability < consumption);
    assert!(poll.contains("window.is_fullscreen()"));
    assert!(poll.contains("window.is_maximized()"));

    let window = include_str!("window.rs");
    assert!(window.contains("let (monitor, monitor_geometry) = current_player_monitor(window)?"));
    assert!(window.contains("bounds.monitor.is_none()"));
    assert!(window.contains("monitor_fit_work_area(monitor_geometry, reported_size)"));
    assert!(window.contains("must not\n    // stall a one-shot fit"));
    assert!(window.contains("monitor-fallback-missing"));
    assert!(window.contains("monitor-fallback-stale"));
    assert!(!window.contains("bounded_monitor_work_area"));
    assert!(window.contains("monitor workarea unavailable"));
    assert!(!window.contains("window fit skipped: workarea unavailable"));
}

#[test]
fn monitor_log_tokens_are_single_line_and_nonempty() {
    assert_eq!(sanitize_monitor_log_token("HDMI-A-1"), "HDMI-A-1");
    assert_eq!(
        sanitize_monitor_log_token("Built in\nDisplay"),
        "Built-in-Display"
    );
    assert_eq!(sanitize_monitor_log_token(""), "unknown");
}

#[test]
fn player_close_returns_to_gtk_before_mpv_teardown() {
    let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK.lock().unwrap();
    let context = glib::MainContext::default();
    let _context_guard = context.acquire().unwrap();
    let application = gtk::gio::Application::new(None, gtk::gio::ApplicationFlags::NON_UNIQUE);
    let teardown_started = Rc::new(Cell::new(false));
    let observed_teardown = Rc::clone(&teardown_started);

    finish_after_save_shutdown(&application, None, move || observed_teardown.set(true));
    assert!(
        !teardown_started.get(),
        "the close handler must return before engine teardown starts"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while !teardown_started.get() && Instant::now() < deadline {
        context.iteration(false);
        std::thread::yield_now();
    }
    assert!(
        teardown_started.get(),
        "the GTK main context must run the deferred engine teardown"
    );
}

#[test]
fn flatpak_detection_accepts_the_runtime_id_or_sandbox_marker() {
    use std::ffi::OsStr;

    assert!(flatpak_install_detected(
        Some(OsStr::new("com.befeast.okplayer")),
        false
    ));
    assert!(flatpak_install_detected(None, true));
    assert!(!flatpak_install_detected(None, false));
    assert!(!flatpak_install_detected(Some(OsStr::new("")), false));
}

#[test]
fn dri_probe_requires_an_openable_render_or_card_entry() {
    let root = unique_temp_dir("okp-dri-probe");
    assert!(!accessible_dri_device_exists(root.path()));

    fs::write(root.path().join("unrelated"), b"not a DRI node")
        .expect("unrelated fixture should be written");
    assert!(!accessible_dri_device_exists(root.path()));

    fs::write(root.path().join("renderD128"), b"test DRI node")
        .expect("render-node fixture should be written");
    assert!(accessible_dri_device_exists(root.path()));
}

#[test]
fn software_renderer_failure_reuses_the_in_player_error_surface() {
    let state = Rc::new(RefCell::new(PlayerState {
        renderer_mode: LinuxRendererMode::FlatpakSoftwareNoDri,
        ..PlayerState::default()
    }));

    fail_software_renderer(&state, "software renderer test failure");

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    let diagnostic = state
        .last_load_diagnostic
        .as_ref()
        .expect("renderer failure should drive the existing error card");
    assert_eq!(diagnostic.title, "Graphics access unavailable");
    assert!(diagnostic.message.contains("GPU/DRI"));
    assert!(diagnostic.message.contains("--device=dri"));
}

#[test]
fn about_display_version_keeps_about_layout_compact() {
    assert_eq!(about_display_version("0.1.0-linux-alpha.77"), "0.1.0");
    assert_eq!(about_display_version("1.0.0"), "1.0.0");
}

#[test]
fn linux_gapless_setting_is_honestly_deferred() {
    assert_eq!(
        LINUX_GAPLESS_CAPABILITY,
        GaplessPlaybackCapability::Deferred
    );

    let setting = gapless_setting_state(true, LINUX_GAPLESS_CAPABILITY);
    assert!(!setting.enabled);
    assert!(!setting.can_toggle);
    assert_eq!(setting.state_label, "Deferred");
    assert_eq!(setting.action_label, "Unavailable");
    assert!(setting.detail.contains("after end-of-file"));
}

#[test]
fn available_gapless_setting_reflects_the_persisted_preference() {
    let off = gapless_setting_state(false, GaplessPlaybackCapability::Available);
    assert!(!off.enabled);
    assert!(off.can_toggle);
    assert_eq!(off.state_label, "Off");
    assert_eq!(off.action_label, "Turn on");

    let on = gapless_setting_state(true, GaplessPlaybackCapability::Available);
    assert!(on.enabled);
    assert_eq!(on.state_label, "On");
    assert_eq!(on.action_label, "Turn off");
}

#[test]
fn video_hardware_decode_uses_the_shared_settings_switch_geometry() {
    assert_eq!(SETTINGS_SWITCH_WIDTH, 39);
    assert_eq!(SETTINGS_SWITCH_HEIGHT, 22);
    assert_eq!(SETTINGS_SWITCH_KNOB_SIZE, 16);
    assert_eq!(SETTINGS_SWITCH_WIDTH + 3 * 2, 45);
    assert_eq!(SETTINGS_SWITCH_HEIGHT + 3 * 2, 28);

    let css = include_str!("css.rs");
    for rule in [
        "button.okp-settings-switch {",
        "min-width: 39px;",
        "min-height: 22px;",
        "padding: 3px;",
        ".okp-settings-switch-knob {",
        "min-width: 16px;",
        "min-height: 16px;",
    ] {
        assert!(css.contains(rule), "missing Settings switch rule: {rule}");
    }

    let video_settings = include_str!("settings_pages.rs");
    let hwdec_row = video_settings
        .split("pub(crate) fn settings_hwdec_row")
        .nth(1)
        .and_then(|source| {
            source
                .split("pub(crate) fn settings_hdr_handling_row")
                .next()
        })
        .expect("hardware decode row source should remain available");
    assert!(hwdec_row.contains("settings_switch_button(enabled, \"Hardware decode\")"));
    assert!(hwdec_row.contains("set_settings_switch_active(button, enabled)"));
    assert!(!hwdec_row.contains("gtk::Switch"));

    let playback_row = video_settings
        .split("pub(crate) fn settings_playback_switch_row")
        .nth(1)
        .and_then(|source| source.split("pub(crate) fn settings_repeat_row").next())
        .expect("playback switch row source should remain available");
    assert!(playback_row.contains("settings_switch_button(active, title)"));

    let updates = include_str!("updates.rs");
    assert!(updates.contains("settings_switch_button(auto_check_enabled, \"Automatic checks\")"));

    let switch = include_str!("settings_switch.rs");
    assert!(switch.contains("AccessibleRole::Switch"));
    assert!(switch.contains("accessible::State::Checked"));
}

#[test]
fn floating_volume_control_keeps_a_fixed_osc_footprint() {
    assert_eq!(VOLUME_RESTING_SIZE, 34);
    assert_eq!(VOLUME_WICK_WIDTH, 18);
    assert_eq!(VOLUME_WICK_HEIGHT, 3);
    assert_eq!(VOLUME_TRACK_WIDTH, 122);
    assert_eq!(VOLUME_TRACK_HEIGHT, 6);
    assert_eq!(VOLUME_THUMB_SIZE, 14);
    assert_eq!(VOLUME_CAPSULE_OFFSET, 10);
    assert_eq!(VOLUME_HOVER_GRACE_MS, 420);
    assert_eq!(VOLUME_COLLAPSE_MS, 120);
}

#[test]
fn volume_fill_ends_at_the_thumb_centre_gtk_places() {
    // GtkRange places a 14px thumb at (122 - 14) * fraction, so its centre runs 7..115;
    // the drawn fill must end there, not on the bare 3..119 rail (#1183).
    let width = f64::from(VOLUME_TRACK_WIDTH);
    let thumb = f64::from(VOLUME_THUMB_SIZE);
    for level in [0.0, 13.0, 64.0, 100.0, 124.0, 130.0] {
        let gtk_centre = (width - thumb) * (level / okp_core::volume::MAX_VOLUME) + thumb / 2.0;
        let fill = volume_fill_end(width, okp_core::volume::VolumeState::new(level));
        assert!(
            (fill - gtk_centre).abs() < 1e-9,
            "level {level}: {fill} vs {gtk_centre}"
        );
    }
}

#[test]
fn timeline_layers_share_one_vertical_center_at_normal_and_live_widths() {
    for width in [300, 900] {
        let geometry = timeline_geometry(width, TIMELINE_HEIGHT, 0.25, 0.70);
        assert_eq!(geometry.trough.y, geometry.buffered.y);
        assert_eq!(geometry.trough.y, geometry.played.y);
        assert_eq!(geometry.trough.height, geometry.buffered.height);
        assert_eq!(geometry.trough.height, geometry.played.height);
        assert_eq!(geometry.trough.center_y(), geometry.buffered.center_y());
        assert_eq!(geometry.trough.center_y(), geometry.played.center_y());
        assert_eq!(geometry.trough.center_y(), geometry.thumb_center_y);
        assert_eq!(geometry.trough.height, TIMELINE_RAIL_HEIGHT);
    }
}

#[test]
fn floating_volume_readout_rect_centers_above_slider_at_wide_and_compact_widths() {
    // 1920x1080 wide shell with centered 1160px OSC: slider center 1260, bar top 50, pill 62x34.
    assert_eq!(
        floating_volume_readout_rect(1920, 156, 1260.0, 50.0, 62, 34),
        (1229, 8)
    );
    // 960x540 compact shell with 932px OSC: slider center 740, bar top 50, pill 62x34.
    assert_eq!(
        floating_volume_readout_rect(960, 156, 740.0, 50.0, 62, 34),
        (709, 8)
    );
    // Clamping near the horizontal and vertical host bounds.
    assert_eq!(
        floating_volume_readout_rect(960, 156, 10.0, 20.0, 62, 34),
        (8, 4)
    );
    assert_eq!(
        floating_volume_readout_rect(960, 156, 955.0, 200.0, 62, 34),
        (890, 118)
    );
}

#[test]
fn volume_readout_anchor_tracks_thumb_center_and_top_edge() {
    let unity = volume::VolumeState::new(volume::UNITY_VOLUME);
    let low = volume::VolumeState::new(20.0);
    let (low_x, low_y) = volume_readout_anchor(122.0, 30.0, low);
    let (unity_x, unity_y) = volume_readout_anchor(122.0, 30.0, unity);
    assert!(
        unity_x > 61.0,
        "100% volume thumb sits right of track midpoint (got {unity_x})"
    );
    assert!(
        unity_x > low_x,
        "anchor must follow the thumb horizontally (low={low_x}, unity={unity_x})"
    );
    assert_eq!(low_y, 8.0);
    assert_eq!(unity_y, 8.0);
}

#[test]
fn floating_volume_css_pins_capsule_geometry_motion_and_state_colors() {
    let css = include_str!("css.rs");
    for required in [
        "padding: 9px 13px;",
        "border-radius: 13px;",
        "background: rgba(28, 28, 32, 0.72);",
        "min-width: 122px;",
        "min-height: 14px;",
        "transition: opacity 150ms cubic-bezier(0.25, 0.1, 0.25, 1), transform 150ms cubic-bezier(0.25, 0.1, 0.25, 1);",
        "transition: opacity 120ms cubic-bezier(0.25, 0.1, 0.25, 1), transform 120ms cubic-bezier(0.25, 0.1, 0.25, 1);",
    ] {
        assert!(css.contains(required), "missing volume CSS: {required}");
    }

    let controls = include_str!("controls.rs");
    // The unity marker sits on the thumb-centre geometry the pointer maps through.
    assert!(controls.contains("x_for_level(volume::UNITY_VOLUME)"));
}

#[test]
fn mute_is_a_bindable_m_shortcut() {
    assert_eq!(ShortcutAction::Mute.id(), "mute");
    assert_eq!(ShortcutAction::Mute.default_shortcut(), "M");
    assert!(
        shortcuts::default_bindings().iter().any(|binding| {
            binding.action == ShortcutAction::Mute && binding.chord.label() == "M"
        })
    );
}

#[test]
fn bare_space_is_the_canonical_player_command_with_lock_masks_ignored() {
    assert!(is_canonical_player_space(
        gdk::Key::space,
        gdk::ModifierType::empty()
    ));
    assert!(is_canonical_player_space(
        gdk::Key::space,
        gdk::ModifierType::LOCK_MASK
    ));
    assert!(!is_canonical_player_space(
        gdk::Key::space,
        gdk::ModifierType::SHIFT_MASK
    ));
    assert!(!is_canonical_player_space(
        gdk::Key::Return,
        gdk::ModifierType::empty()
    ));
}

#[test]
fn bare_x_closes_media_with_lock_masks_ignored() {
    let root = unique_temp_dir("okp-close-media-key");
    let settings = settings::SettingsStore::open_at(root.path().join("settings.json"));
    let bindings = active_shortcut_bindings(&settings);
    let action = |key, modifiers| {
        key_press_in_layout(key, 53, modifiers, |_, _| Some(gdk::Key::x)).action(&bindings)
    };
    for (key, modifiers) in [
        (gdk::Key::x, gdk::ModifierType::empty()),
        (gdk::Key::x, gdk::ModifierType::LOCK_MASK),
        // Caps Lock reports the upper-case keyval with no Shift held.
        (gdk::Key::X, gdk::ModifierType::LOCK_MASK),
    ] {
        assert_eq!(
            action(key, modifiers),
            Some(ShortcutAction::CloseMedia),
            "{key:?} with {modifiers:?}"
        );
    }
    for modifiers in [gdk::ModifierType::CONTROL_MASK, gdk::ModifierType::ALT_MASK] {
        assert_ne!(
            action(gdk::Key::x, modifiers),
            Some(ShortcutAction::CloseMedia),
            "x with {modifiers:?} is not Close Media"
        );
    }
}

#[test]
fn keyboard_traces_name_the_focused_control_by_its_own_class() {
    // The pin keeps focus after the always-on-top click (#1233): the trace names it.
    assert_eq!(
        focus_label(
            "GtkButton",
            [
                "flat",
                "image-button",
                "okp-player-window-control",
                "okp-player-window-pin",
                "is-selected",
            ],
        ),
        "okp-player-window-pin"
    );
    assert_eq!(
        focus_label("GtkMenuButton", ["popup", "okp-osc-speed"]),
        "okp-osc-speed"
    );
    assert_eq!(focus_label("GtkButton", ["flat"]), "GtkButton");
    assert_eq!(focus_label("GtkLabel", []), "GtkLabel");
}

#[test]
fn player_space_capture_precedes_button_activation_and_preserves_editors() {
    let keyboard = include_str!("keyboard.rs");
    for required in [
        "gtk::PropagationPhase::Capture",
        "connect_key_released",
        "gtk::Editable",
        "gtk::TextView",
        "is-capturing",
        "toggle_play_pause(&state)",
        "glib::Propagation::Stop",
    ] {
        assert!(
            keyboard.contains(required),
            "missing Space contract: {required}"
        );
    }
    assert!(!keyboard.contains("mpv.cycle_pause()"));

    let settings = include_str!("settings_window.rs");
    assert!(settings.contains("connect_companion_play_pause_space"));
    assert!(settings.contains("focus_settings_navigation"));
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn settings_initial_focus_allows_held_space_and_preserves_search_typing() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());

        open_settings_window(&parent, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(20);
        let window = existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();

        assert!(
            !focus_owns_space(&window),
            "opening Settings must not auto-focus an editable search entry that swallows Space"
        );

        let latch = RefCell::new(KeyPressLatch::default());
        let dispatches = Cell::new(0usize);
        assert_eq!(
            handle_player_space(
                &window,
                &latch,
                gdk::Key::space,
                gdk::ModifierType::empty(),
                || dispatches.set(dispatches.get() + 1),
            ),
            Some(glib::Propagation::Stop)
        );
        for _ in 0..10 {
            assert_eq!(
                handle_player_space(
                    &window,
                    &latch,
                    gdk::Key::space,
                    gdk::ModifierType::empty(),
                    || dispatches.set(dispatches.get() + 1),
                ),
                Some(glib::Propagation::Stop)
            );
        }
        assert_eq!(
            dispatches.get(),
            1,
            "held Space from Settings must dispatch Play/Pause exactly once"
        );

        latch.borrow_mut().release();
        assert_eq!(
            handle_player_space(
                &window,
                &latch,
                gdk::Key::space,
                gdk::ModifierType::empty(),
                || dispatches.set(dispatches.get() + 1),
            ),
            Some(glib::Propagation::Stop)
        );
        assert_eq!(
            dispatches.get(),
            2,
            "releasing Space must allow the next physical press to dispatch again"
        );
        latch.borrow_mut().release();

        // Negative control: explicitly focusing Settings search must still let Space type.
        let content = window.child().unwrap();
        let search = descendants_with_class(&content, "okp-settings-search")
            .into_iter()
            .next()
            .expect("Settings search entry exists");
        assert!(
            search.grab_focus(),
            "Settings search entry remains focusable"
        );
        settle_main_loop(10);
        assert!(
            focus_owns_space(&window),
            "focused Settings search entry must own Space for typing"
        );
        assert_eq!(
            handle_player_space(
                &window,
                &latch,
                gdk::Key::space,
                gdk::ModifierType::empty(),
                || dispatches.set(dispatches.get() + 1),
            ),
            Some(glib::Propagation::Proceed)
        );
        assert_eq!(
            dispatches.get(),
            2,
            "Space while Settings search is focused must not dispatch Play/Pause"
        );

        // Warm reopen: closing Settings while search was focused and reopening it must
        // restore focus to navigation so Space dispatches Play/Pause again.
        window.set_visible(false);
        settle_main_loop(10);
        open_settings_window(&parent, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(20);
        assert!(
            !focus_owns_space(&window),
            "reopening Settings must not leave focus stuck inside the search entry"
        );
        assert_eq!(
            handle_player_space(
                &window,
                &latch,
                gdk::Key::space,
                gdk::ModifierType::empty(),
                || dispatches.set(dispatches.get() + 1),
            ),
            Some(glib::Propagation::Stop)
        );
        assert_eq!(dispatches.get(), 3);

        window.destroy();
        parent.destroy();
    });
}

#[test]
fn volume_wheel_and_arrow_events_map_to_the_canonical_steps() {
    assert_eq!(volume_scroll_delta(-1.0, false), Some(1.0));
    assert_eq!(volume_scroll_delta(1.0, false), Some(-1.0));
    assert_eq!(volume_scroll_delta(-1.0, true), Some(0.1));
    assert_eq!(volume_scroll_delta(1.0, true), Some(-0.1));
    assert_eq!(volume_scroll_delta(0.0, false), None);
    assert_eq!(volume_key_delta(gdk::Key::Up), Some(1.0));
    assert_eq!(volume_key_delta(gdk::Key::Right), Some(1.0));
    assert_eq!(volume_key_delta(gdk::Key::Down), Some(-1.0));
    assert_eq!(volume_key_delta(gdk::Key::Left), Some(-1.0));
    assert_eq!(volume_key_delta(gdk::Key::space), None);
}

#[test]
fn about_channel_separates_linux_release_track_from_version() {
    assert_eq!(about_display_channel("0.1.0-linux-alpha.77"), "Linux alpha");
    // Sentence case, as every other heading of the About page.
    assert_eq!(about_hero_channel("Linux alpha"), "Alpha");
    assert_eq!(about_display_channel("1.0.0-linux"), "Linux");
    assert_eq!(about_hero_channel("Linux"), "Linux");
}

#[test]
fn about_states_hardware_decode_and_ffmpeg_in_words_without_tags() {
    assert_eq!(about_hwdec_label("on"), "On");
    assert_eq!(about_hwdec_label("auto-safe"), "On");
    assert_eq!(about_hwdec_label("off"), "Off");
    assert_eq!(about_hwdec_label("no"), "Off");
    assert_eq!(about_ffmpeg_label("n9.1"), "n9.1 (system)");
    assert_eq!(about_ffmpeg_label("system"), "System");
}

#[test]
fn a_development_build_reports_the_0_11_release_line() {
    // OKP_BUILD_VERSION, else the nearest v<semver> tag's release line, else the crate.
    // Before R6 an untagged development build said 0.1.0.
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.11.0");
    if APP_PACKAGE_KIND == "development" {
        let line: Vec<u64> = APP_BUILD_VERSION
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect();
        assert!(
            line.as_slice() >= [0, 11, 0].as_slice(),
            "development build reports {APP_BUILD_VERSION}"
        );
    }
}

#[test]
fn a_settings_row_with_a_value_and_controls_stacks_in_a_narrow_window() {
    // Delay · 0 ms · -50 / +50 / Reset: three parts, stacked.
    assert!(settings_row_stacks_when_narrow(&["okp-settings-row"], 3));
    // A label and a switch keep their row.
    assert!(!settings_row_stacks_when_narrow(&["okp-settings-row"], 2));
    // Copy Diagnostics · Refresh Database: buttons one above the other.
    assert!(settings_row_stacks_when_narrow(
        &["okp-settings-action-row"],
        2
    ));
    assert!(!settings_row_stacks_when_narrow(
        &["okp-settings-switch-row"],
        3
    ));
    // A shortcut: its action, two key chips and Reset.
    assert!(settings_row_stacks_when_narrow(&["okp-shortcut-row"], 4));
}

#[test]
fn the_settings_rail_folds_into_a_page_picker_below_the_reference_width() {
    assert!(settings_rail_folds(440));
    assert!(settings_rail_folds(640));
    assert!(settings_rail_folds(SETTINGS_REFERENCE_WIDTH - 1));
    assert!(!settings_rail_folds(SETTINGS_REFERENCE_WIDTH));
    assert!(!settings_rail_folds(870));
    // An unmapped window reports no width yet: keep the rail.
    assert!(!settings_rail_folds(0));
}

/// A display the reference shell does not fit on (#719): the window is clamped to the work
/// area, and at that width the rail folds, so nothing holds the window at the two-column
/// 760 px and its right edge stays on screen. Where the reference fits, both columns stay.
#[test]
fn settings_on_a_display_narrower_than_the_reference_folds_its_rail_to_fit() {
    let settings_width = |width: i32| {
        companion_window_core::companion_window_size(
            CompanionWindowKind::Settings,
            None,
            window_fit::WindowRect {
                x: 0,
                y: 0,
                width,
                height: 432,
            },
        )
        .width
    };
    for work_area_width in [640, 700, SETTINGS_REFERENCE_WIDTH - 1] {
        let width = settings_width(work_area_width);
        assert!(width <= work_area_width, "{width} > {work_area_width}");
        assert!(settings_rail_folds(width), "two columns at {width}px");
    }
    for work_area_width in [SETTINGS_REFERENCE_WIDTH, 1280, 3840] {
        let width = settings_width(work_area_width);
        assert_eq!(width, SETTINGS_REFERENCE_WIDTH);
        assert!(!settings_rail_folds(width));
        // Folded or not, the columns the window shows add up to no more than it has.
        assert!(SETTINGS_RAIL_WIDTH + SETTINGS_CONTENT_WIDTH <= width);
    }
}

#[test]
fn launcher_identity_resolves_without_replacing_the_about_illustration() {
    // Welcome, MPRIS, and desktop packaging share the launcher mark. About is
    // deliberately bespoke: five graduated frame ticks resolve into playback.
    let path = app_icon_path().expect("shared app icon should resolve");
    assert!(path.is_file(), "resolved icon path should exist: {path:?}");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("com.befeast.okplayer.svg")
    );
    assert_eq!(ABOUT_FRAME_TICKS.len(), 5);
    assert_eq!(ABOUT_FRAME_TICK_OPACITY, [0.10, 0.18, 0.30, 0.44, 0.62]);
}

#[test]
fn linux_identity_preserves_launcher_tile_and_separate_about_illustration() {
    // Every packaged launcher icon is the one the AppImage installs for the user, a single
    // flat SVG document (QtSvg draws a nested <svg> as nothing), in the blue identity.
    let packaging = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux");
    for icon in &crate::appimage_install::LAUNCHER_ICONS {
        let packaged = if icon.relative.starts_with("scalable/") {
            packaging.join("com.befeast.okplayer.svg")
        } else {
            packaging.join("icons/hicolor").join(icon.relative)
        };
        let bytes = fs::read(&packaged).expect("packaged launcher icon should be readable");
        assert_eq!(bytes, icon.current, "{}", icon.relative);
        assert!(
            !icon
                .legacy_sha256
                .contains(&okp_core::sha256sums::sha256_hex(&bytes).as_str()),
            "{} still ships the legacy icon",
            icon.relative
        );
    }
    assert_eq!(ABOUT_FRAME_TICKS.len(), 5);
    assert_eq!(ABOUT_FRAME_TICK_OPACITY, [0.10, 0.18, 0.30, 0.44, 0.62]);
}

#[test]
fn linux_packaging_installs_launcher_identity_asset() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let desktop =
        fs::read_to_string(root.join("rust/packaging/linux/com.befeast.okplayer.desktop"))
            .expect("desktop entry should be readable");
    assert!(
        desktop
            .lines()
            .any(|line| line == "Icon=com.befeast.okplayer")
    );

    for script in ["package-linux-deb.sh", "package-linux-velopack.sh"] {
        let contents = fs::read_to_string(root.join("scripts").join(script))
            .expect("packaging script should be readable");
        assert!(contents.contains("com.befeast.okplayer.svg"));
        assert!(contents.contains("for size in 16 24 32 48 64"));
        assert!(contents.contains("usr/share/icons/hicolor/${size}x${size}/apps"));
        assert!(contents.contains("okp_use_linux_bundled_mpv package"));
        assert!(contents.contains("verify-linux-bundled-mpv.sh"));
        assert!(contents.contains("OKP_BUNDLED_MPV_RUNTIME_DIR"));
    }

    let velopack = fs::read_to_string(root.join("scripts/package-linux-velopack.sh"))
        .expect("Velopack packaging script should be readable");
    assert!(velopack.contains("okp-candidate\" stage-velopack"));
    assert!(velopack.contains("--appimage-extract"));
    assert!(!velopack.contains("$PACK_ID.AppImage"));
    assert!(!velopack.contains("$PACK_ID-$VERSION-linux-full.nupkg"));
}

#[test]
fn linux_packages_pin_and_bundle_the_embedded_wayland_mpv() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let prepare = fs::read_to_string(root.join("scripts/prepare-linux-bundled-mpv.sh"))
        .expect("bundled mpv preparation script should be readable");
    let local_build = fs::read_to_string(root.join("scripts/build-local-mpv.sh"))
        .expect("local mpv build script should be readable");
    let verify = fs::read_to_string(root.join("scripts/verify-linux-bundled-mpv.sh"))
        .expect("bundled mpv verification script should be readable");
    let collect = fs::read_to_string(root.join("scripts/collect-linux-bundled-mpv-runtime.sh"))
        .expect("bundled mpv runtime collector should be readable");
    let portability = fs::read_to_string(root.join("scripts/verify-linux-package-portability.sh"))
        .expect("cross-distro portability gate should be readable");
    let deb = fs::read_to_string(root.join("scripts/package-linux-deb.sh"))
        .expect("Debian packaging script should be readable");
    let velopack_package = fs::read_to_string(root.join("scripts/package-linux-velopack.sh"))
        .expect("Velopack packaging script should be readable");
    let portable_builder = fs::read_to_string(root.join("scripts/build-linux-portable-package.sh"))
        .expect("portable package builder should be readable");
    let portable_image = fs::read_to_string(root.join("scripts/linux-portable-builder.Dockerfile"))
        .expect("portable package builder image should be readable");
    let candidate = fs::read_to_string(root.join("scripts/build-linux-candidate.sh"))
        .expect("candidate builder should be readable");

    assert!(prepare.contains("UPSTREAM_TAG=\"v0.40.0\""));
    assert!(prepare.contains("UPSTREAM_COMMIT=\"e48ac7ce08462f5e33af6ef9deeac6fa87eef01e\""));
    assert!(local_build.contains("mpv-v0.40.0-wayland-embed.patch"));
    assert!(local_build.contains("mpv-v0.40.0-ffmpeg-8.patch"));
    assert!(collect.contains("patchelf --set-rpath '$ORIGIN'"));
    assert!(collect.contains("bundled-runtime.sha256"));
    assert!(collect.contains("okp_is_linux_platform_runtime"));
    assert!(collect.contains("okp_is_linux_namespaced_media_source"));
    assert!(collect.contains("patchelf --replace-needed"));
    assert!(collect.contains("patchelf --set-soname"));
    assert!(collect.contains("Refusing to queue target platform library"));
    assert!(verify.contains("wayland-embed-display"));
    assert!(verify.contains("Packaged binary resolved libmpv outside its payload"));
    assert!(verify.contains("libavcodec.so"));
    assert!(verify.contains("libokp-libjpeg.so"));
    assert!(verify.contains("unnamespaced media runtime"));
    assert!(verify.contains("okp_verify_linux_bundled_runtime_manifest"));
    assert!(portability.contains("debian:testing-slim"));
    assert!(portability.contains("ubuntu:26.04"));
    assert!(portability.contains("no-bundled-glibc-runtime"));
    assert!(portability.contains("portability ldd:"));
    assert!(portability.contains("smoke-linux-narrow-width.sh"));
    assert!(portability.contains("smoke-linux-fullscreen-chrome.sh"));
    assert!(portability.contains("portability media render:"));
    assert!(portability.contains("appimage-media-fullscreen"));
    assert!(portability.contains("debian-media-fullscreen"));
    assert!(portability.contains("portability build marker:"));
    assert!(portability.contains("EXPECTED_BUILD_MARKER"));
    assert!(portability.contains("dpkg-deb -f \"/artifacts/deb/$DEB_NAME\" Depends"));
    assert!(portability.contains("apt-get satisfy -y --no-install-recommends \"$depends\""));
    let dependency_install = portability
        .find("apt-get satisfy -y --no-install-recommends \"$depends\"")
        .expect("package dependencies should be installed in the target container");
    let appimage_container_check = portability
        .find("check_elf_tree \"$APP_ROOT\"\n")
        .expect("AppImage ELF tree should be checked in the target container");
    assert!(dependency_install < appimage_container_check);
    assert!(!deb.contains("libmpv2"));
    assert!(deb.contains("Recommends: ffmpeg"));
    assert!(deb.contains("libasound2 | libasound2t64"));
    assert!(!deb.contains("libjpeg-turbo8 | libjpeg62-turbo | libjpeg8"));
    assert!(deb.contains("libwebp7"));
    assert!(deb.contains("libwebpmux3"));
    assert!(deb.contains("libpng16-16 | libpng16-16t64"));
    assert!(deb.contains("libxss1"));
    assert!(deb.contains("libx11-6"));
    assert!(deb.contains("libxcursor1"));
    assert!(deb.contains("libxext6"));
    assert!(deb.contains("libxfixes3"));
    assert!(deb.contains("libxi6"));
    assert!(deb.contains("libxrandr2"));
    assert!(deb.contains("libwayland-cursor0"));
    assert!(deb.contains("libxkbcommon0"));
    assert!(deb.contains("libdecor-0-0"));
    for dependency in [
        "libcairo-gobject2",
        "libcairo2",
        "libdbus-1-3",
        "libffi8",
        "libfontconfig1",
        "libfreetype6",
        "libfribidi0",
        "libgdk-pixbuf-2.0-0",
        "libharfbuzz0b",
        "libpango-1.0-0",
        "libpangocairo-1.0-0",
        "libsystemd0",
        "libudev1",
        "libx11-xcb1",
        "libxcb-dri3-0",
        "libxcb-shape0",
        "libxcb-shm0",
        "libxcb-xfixes0",
        "libxcb1",
        "libxpresent1",
        "libxv1",
    ] {
        assert!(
            deb.contains(dependency),
            "missing Debian dependency: {dependency}"
        );
    }
    assert!(deb.contains("OKP_CANDIDATE_TOOLCHAIN_GATE_SCRIPTS="));
    assert!(velopack_package.contains("OKP_CANDIDATE_TOOLCHAIN_GATE_SCRIPTS="));
    assert!(deb.contains("OKP_CANDIDATE_TOOLCHAIN_REQUIRE_DOTNET_TOOLS=false"));
    assert!(velopack_package.contains("OKP_CANDIDATE_TOOLCHAIN_REQUIRE_DOTNET_TOOLS=true"));
    assert!(portable_builder.contains("linux-portable-builder.Dockerfile"));
    assert!(portable_builder.contains("debian-13-v1"));
    assert!(portable_builder.contains("git -C \"$ROOT\" rev-parse --verify 'HEAD^{commit}'"));
    assert!(portable_builder.contains("-e OKP_BUILD_SHA=\"$BUILD_SHA\""));
    assert!(portable_builder.contains("--target \"$LANE\""));
    assert!(portable_image.contains(
        "FROM debian@sha256:9bb8a3626890e084ab54e888fdd7c4b6d2f119071cd4c5dc5fecb4d73062aa5f"
    ));
    let media_image = portable_image
        .split("FROM media AS deb")
        .next()
        .expect("portable media stage");
    assert!(media_image.contains("--print-portable-debian-packages"));
    assert!(!media_image.contains("dotnet-install.sh"));
    let appimage = portable_image
        .split("FROM media AS appimage")
        .nth(1)
        .expect("portable AppImage stage");
    assert!(appimage.contains("dotnet-install.sh"));
    assert!(appimage.contains("vpk --version 1.2.0"));
    assert!(candidate.contains("run_gate bundled-mpv okp_use_linux_bundled_mpv"));
    // Advisory since the gate split: it must still run, and must no longer be
    // able to withhold a finished package (scripts/tests/candidate-gate-split.Tests.sh).
    assert!(candidate.contains("run_advisory_gate portability-package-smoke"));
}

#[test]
fn embedded_wayland_mpv_keeps_the_retained_egl_plane_visible_during_resize() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let patch = fs::read_to_string(root.join("rust/patches/mpv-v0.40.0-wayland-embed.patch"))
        .expect("Wayland embed patch should be readable");

    assert!(patch.contains("vo_wayland_set_opaque_region(wl, wl->embedded);"));
    assert!(patch.contains("uint32_t alpha = vo->wl->embedded ? 0 : UINT32_MAX;"));
    assert!(patch.contains("uint32_t format = vo->wl->embedded ?"));
    assert!(patch.contains("WL_SHM_FORMAT_ARGB8888 : WL_SHM_FORMAT_XRGB8888;"));
    assert!(patch.contains("wl_subsurface_place_below(wl->embed_subsurface, wl->embed_parent);"));
}

#[test]
fn bundled_runtime_manifest_rejects_target_desktop_libraries() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let policy = root.join("scripts/linux-bundled-mpv-runtime-policy.sh");
    let temp = unique_temp_dir("okp-bundled-runtime-policy");
    let manifest = temp.path().join("bundled-runtime.sha256");
    let digest = "0".repeat(64);

    let bundled = [
        "libmpv.so.2",
        "libokp-libjpeg.so.62",
        "libXpresent.so.1",
        "libXss.so.1",
        "libXv.so.1",
        "libxcb-shape.so.0",
        "libwebpmux.so.3",
        "libwayland-cursor.so.0",
        "libdecor-0.so.0",
    ]
    .map(|library| format!("{digest}  {library}\n"))
    .concat();
    fs::write(&manifest, &bundled).expect("bundled runtime manifest should be written");
    let accepted = std::process::Command::new("bash")
        .arg(&policy)
        .arg(&manifest)
        .output()
        .expect("runtime policy should run");
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    for platform_library in [
        "libX11.so.6",
        "libwayland-client.so.0",
        "libcairo.so.2",
        "libpango-1.0.so.0",
        "libfontconfig.so.1",
        "libmount.so.1",
        "libasound.so.2",
        "libasound_module_pcm_pulse.so",
        "libjpeg.so.62",
        "libjpeg.so.8",
        "libturbojpeg.so.0",
        "libtiff.so.6",
        "libtiffxx.so.6",
        "libwebp.so.7",
        "libwebpdemux.so.2",
        "libpng16.so.16",
        "libpng.so.3",
        "libBrokenLocale.so.1",
        "libSegFault.so",
        "libc_malloc_debug.so.0",
        "libcidn.so.1",
        "libmemusage.so",
        "libmvec.so.1",
        "libnss_files.so.2",
        "libpcprofile.so",
        "libthread_db.so.1",
    ] {
        fs::write(
            &manifest,
            format!("{bundled}{digest}  {platform_library}\n"),
        )
        .expect("platform runtime manifest should be written");
        let rejected = std::process::Command::new("bash")
            .arg(&policy)
            .arg(&manifest)
            .output()
            .expect("runtime policy should run");
        assert!(
            !rejected.status.success(),
            "{platform_library} must be rejected"
        );
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains(platform_library),
            "rejection should name {platform_library}"
        );
    }

    let stray_glibc = temp.path().join("libmvec.so.1");
    fs::write(&stray_glibc, b"not an ELF object").expect("stray glibc fixture");
    let rejected = std::process::Command::new("bash")
        .args([
            "-c",
            "source \"$1\"; okp_verify_no_linux_glibc_runtime_files \"$2\"",
            "bash",
        ])
        .arg(&policy)
        .arg(temp.path())
        .output()
        .expect("runtime file policy should run");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("libmvec.so.1"));
}

#[test]
fn real_velopack_pack_resolves_candidate_channel_artifact_identities() {
    if std::env::var_os("OKP_RUN_VELOPACK_PACK_TEST").is_none() {
        return;
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let version = "0.11.0-beta.0.367";
    let channel = "linux-candidate";
    let package_id = okp_core::velopack_artifacts::LINUX_VELOPACK_PACKAGE_ID;
    let fixture = okp_test_fixtures::run_velopack_pack(
        package_id,
        version,
        channel,
        &root.join("rust/packaging/linux/com.befeast.okplayer.svg"),
    )
    .expect("real Velopack candidate pack should succeed");
    let versioned_name = format!("OK-Player-{version}-x86_64.AppImage");
    let identity = okp_core::velopack_artifacts::stage_versioned_appimage(
        &fixture.output_dir,
        channel,
        package_id,
        version,
        &versioned_name,
    )
    .expect("channel-qualified Velopack outputs should resolve and stage");

    assert_eq!(identity.feed_file_name, "releases.linux-candidate.json");
    assert_eq!(identity.package_id, package_id);
    assert_eq!(identity.version, version);
    assert_eq!(
        identity.full_package_file_name,
        format!("{package_id}-{version}-linux-candidate-full.nupkg")
    );
    assert_eq!(
        identity.appimage_file_name,
        format!("{package_id}-linux-candidate.AppImage")
    );
    assert!(identity.full_package_size > 0);
    assert!(identity.appimage_size > 0);
    let source = fs::read(fixture.output_dir.join(&identity.appimage_file_name))
        .expect("standalone AppImage should be readable");
    let staged = fs::read(fixture.output_dir.join(&versioned_name))
        .expect("versioned AppImage should be readable");
    assert_eq!(staged, source);

    fs::write(fixture.output_dir.join(&identity.appimage_file_name), [])
        .expect("standalone AppImage should be corruptible for the failure regression");
    let error = okp_core::velopack_artifacts::stage_versioned_appimage(
        &fixture.output_dir,
        channel,
        package_id,
        version,
        &versioned_name,
    )
    .expect_err("a corrupt standalone AppImage must fail staging");
    assert!(error.contains("standalone AppImage matching the Full package"));
    assert!(
        !fixture.output_dir.join(&versioned_name).exists(),
        "failure must remove the apparently versioned output"
    );

    let public_fixture = okp_test_fixtures::run_velopack_pack(
        package_id,
        version,
        "linux",
        &root.join("rust/packaging/linux/com.befeast.okplayer.svg"),
    )
    .expect("real Velopack public pack should succeed");
    let public_identity = okp_core::velopack_artifacts::stage_versioned_appimage(
        &public_fixture.output_dir,
        "linux",
        package_id,
        version,
        &versioned_name,
    )
    .expect("public-channel Velopack outputs should remain supported");
    assert_eq!(public_identity.feed_file_name, "releases.linux.json");
    assert_eq!(
        public_identity.full_package_file_name,
        format!("{package_id}-{version}-linux-full.nupkg")
    );
    assert_eq!(
        public_identity.appimage_file_name,
        format!("{package_id}.AppImage")
    );
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn gtk_identity_uses_vector_widgets_instead_of_host_font_marks() {
    on_gtk_thread(|| {
        let tile = launcher_brand_tile(48, "test-brand");
        let picture = tile
            .first_child()
            .unwrap()
            .downcast::<gtk::Picture>()
            .unwrap();
        let texture = picture
            .paintable()
            .unwrap()
            .downcast::<gdk::MemoryTexture>()
            .unwrap();
        assert_eq!((texture.width(), texture.height()), (48, 48));
        assert!(!picture.can_target());
        assert!(find_descendant::<gtk::Label>(tile.upcast_ref()).is_none());

        let mark = canonical_brand_mark(20, 11, "test-mark");
        assert_eq!((mark.content_width(), mark.content_height()), (20, 11));
        assert!(!mark.can_target());
    });
}

#[test]
fn volume_and_audio_track_actions_use_distinct_icon_identities() {
    let controls = include_str!("controls.rs");

    // Volume keeps the speaker/level glyph in both resting and reactive states.
    assert!(
        controls.contains("gtk::Image::from_icon_name(\"okp-audio-volume-high-symbolic\")"),
        "volume control must keep the speaker/level icon"
    );

    // The audio-track/output action reads as a distinct music-track semantic,
    // rendered in-process so a sparse packaged icon theme cannot erase it.
    assert!(
        controls.contains("audio_track_icon(AUDIO_TRACK_ICON_SIZE)"),
        "audio-track/output action must use the bundled music-track glyph"
    );
    assert!(
        !controls.contains("audio-speakers-symbolic"),
        "regression guard: no second speaker glyph on the audio action"
    );
    assert!(!controls.contains("audio-headphones-symbolic"));

    // Distinct accessible names and tooltips: Volume versus Audio tracks / output.
    assert!(controls.contains("gtk::accessible::Property::Label(\"Volume\")"));
    assert!(controls.contains("set_tooltip_text(Some(\"Audio tracks / output\"))"));
    assert!(controls.contains("gtk::accessible::Property::Label(\"Audio tracks / output\")"));
}

#[test]
fn audio_track_glyph_paints_real_pixels_without_an_icon_theme() {
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, 19, 19).expect("audio glyph surface");
    let cr = cairo::Context::new(&surface).expect("audio glyph context");
    draw_audio_track_glyph(&cr, 19, 19, gdk::RGBA::WHITE);
    drop(cr);
    surface.flush();

    let painted_bytes = surface
        .data()
        .expect("audio glyph pixels")
        .iter()
        .filter(|&&channel| channel != 0)
        .count();
    assert!(
        painted_bytes > 80,
        "music-track glyph rendered no usable pixels"
    );
    assert!(
        painted_bytes < 900,
        "music-track glyph unexpectedly filled its allocation"
    );
}

#[test]
fn settings_stays_in_the_width_safe_bottom_more_menu() {
    for has_media in [false, true] {
        let context = PlayerCommandContext {
            has_media,
            ..Default::default()
        };
        let commands =
            player_commands::resolve_player_commands(PlayerCommandSurface::More, context, |_| None);
        let settings: Vec<_> = commands
            .iter()
            .filter(|command| command.id == PlayerCommandId::OpenSettings)
            .collect();
        assert_eq!(settings.len(), 1);
        assert!(settings[0].enabled);
    }
}

#[test]
fn adaptive_osc_bar_collapses_into_overflow_without_overlap() {
    use crate::osc_bar::{VideoIIIKind, plan_video_iii_layout};
    use okp_core::osc_overflow::OscControlId;

    let slots = vec![
        (VideoIIIKind::MediaInfo, 220, 32),
        (VideoIIIKind::Core(OscControlId::Play), 40, 40),
        (VideoIIIKind::Core(OscControlId::Previous), 32, 32),
        (VideoIIIKind::Core(OscControlId::Next), 32, 32),
        (VideoIIIKind::Core(OscControlId::Elapsed), 52, 20),
        (VideoIIIKind::Core(OscControlId::Timeline), 48, 20),
        (VideoIIIKind::Core(OscControlId::Duration), 52, 20),
        (VideoIIIKind::Core(OscControlId::Volume), 196, 34),
        (VideoIIIKind::Core(OscControlId::Speed), 48, 30),
        (VideoIIIKind::Core(OscControlId::Subtitles), 32, 30),
        (VideoIIIKind::Core(OscControlId::Audio), 32, 30),
        (VideoIIIKind::PanelDivider, 1, 20),
        (VideoIIIKind::Core(OscControlId::Chapters), 92, 30),
        (VideoIIIKind::UpNext, 86, 30),
        (VideoIIIKind::Core(OscControlId::Screenshot), 32, 30),
        (VideoIIIKind::MediaInfoButton, 32, 30),
        (VideoIIIKind::Core(OscControlId::Fullscreen), 32, 30),
        (VideoIIIKind::Core(OscControlId::Overflow), 32, 30),
    ];

    for width in [390, 440, 620, 680, 900, 1280] {
        let height = if width < 680 { 124 } else { 86 };
        let layout = plan_video_iii_layout(width, height, &slots, false);
        let visible: Vec<_> = layout.placements.iter().filter(|p| p.visible).collect();
        assert!(
            visible
                .iter()
                .any(|p| p.kind == VideoIIIKind::Core(OscControlId::Overflow)),
            "More is unreachable at width {width}"
        );
        if width >= 680 {
            assert!(
                visible
                    .iter()
                    .any(|p| p.kind == VideoIIIKind::MediaInfoButton),
                "Video Details / Media Information button must be visible at width {width}"
            );
        }
        for i in 0..visible.len() {
            let a = visible[i].rect;
            assert!(
                a.x >= 0 && a.x + a.width <= width,
                "slot {:?} escaped width {width}: {a:?}",
                visible[i].kind
            );
            for b_item in visible.iter().skip(i + 1) {
                let b = b_item.rect;
                let overlap_x = a.x < b.x + b.width && b.x < a.x + a.width;
                let overlap_y = a.y < b.y + b.height && b.y < a.y + a.height;
                assert!(
                    !(overlap_x && overlap_y),
                    "overlap at width {width}: {:?} ({a:?}) vs {:?} ({b:?})",
                    visible[i].kind,
                    b_item.kind
                );
            }
        }
        if width < 680 {
            assert!(
                !layout.collapsed.is_empty(),
                "narrow width {width} must fold secondary controls into overflow"
            );
        }
    }
}

#[test]
fn media_presence_is_the_single_owner_of_standard_osc_mapping() {
    let chrome = include_str!("main.rs");
    let compact = include_str!("compact_mode.rs");

    assert!(chrome.contains("okp_core::osc_visibility::project("));
    assert!(chrome.contains("revealer.set_visible(next.visible)"));
    assert!(chrome.contains("revealer.set_sensitive(next.focusable)"));
    assert!(chrome.contains("revealer.set_can_target(next.hit_testable)"));
    assert!(chrome.contains("if old.visible != next.visible"));
    assert!(chrome.contains("if old.focusable != next.focusable"));
    assert!(chrome.contains("if old.hit_testable != next.hit_testable"));
    assert!(chrome.contains("self.has_media.replace(has_media) != has_media"));
    assert!(chrome.contains("self.surface_suppressed.replace(suppressed) != suppressed"));

    assert!(!compact.contains("standard_osc"));
    assert!(!compact.contains("self.chrome.widget().set_visible"));
    assert!(compact.contains("self.chrome.set_surface_suppressed(compact)"));
}

#[test]
fn overflow_menu_surfaces_every_collapsed_control_action() {
    let popovers = include_str!("track_popovers.rs");
    let registry = player_commands::player_command_registry();

    for id in [
        PlayerCommandId::PlayPause,
        PlayerCommandId::PlaybackSpeed,
        PlayerCommandId::Subtitles,
        PlayerCommandId::AudioTrack,
        PlayerCommandId::ChaptersUpNext,
        PlayerCommandId::SaveFrame,
        PlayerCommandId::Fullscreen,
        PlayerCommandId::OpenSettings,
    ] {
        assert!(registry.iter().any(|command| command.id == id));
    }
    assert!(popovers.contains("populate_speed_popover(popover"));
    assert!(popovers.contains("populate_subtitle_popover("));
    assert!(popovers.contains("populate_audio_popover(popover"));
    assert!(popovers.contains("reach.chapters.emit_clicked();"));
    assert!(popovers.contains("reach.screenshot.emit_clicked();"));
    assert!(popovers.contains("reach.fullscreen.emit_clicked();"));
    assert!(popovers.contains("reach.play.emit_clicked();"));
}

#[test]
fn screenshot_surfaces_share_the_same_capture_implementation() {
    let controls = include_str!("controls.rs");
    let keyboard = include_str!("keyboard.rs");
    let playback = include_str!("playback.rs");
    let popovers = include_str!("track_popovers.rs");

    assert!(controls.contains(
        "connect_clicked(move |_| save_screenshot(&screenshot_state, &screenshot_toast, false))"
    ));
    assert!(keyboard.contains("Some(ShortcutAction::SaveScreenshot)"));
    assert!(keyboard.contains("save_screenshot(&state, &status_toast, false);"));
    assert!(keyboard.contains("copy_frame_to_clipboard(&state, &status_toast);"));
    assert!(popovers.contains("Id::SaveFrame =>"));
    assert!(popovers.contains("reach.screenshot.emit_clicked();"));
    assert!(popovers.contains("save_screenshot(state, status_toast, true);"));
    assert!(popovers.contains("copy_frame_to_clipboard(state, status_toast);"));
    // The capture itself (screenshot-raw through the session coordinator) is exercised end
    // to end by scripts/smoke-linux-screenshots-session.sh.
    assert!(playback.contains("render_loop.render_for_screenshot();"));
}

const FULLSCREEN_PLANE: fullscreen_toggle::VideoPlaneGeometry =
    fullscreen_toggle::VideoPlaneGeometry {
        width: 3840,
        height: 2160,
        scale: 2.0,
    };
const RESTORED_PLANE: fullscreen_toggle::VideoPlaneGeometry =
    fullscreen_toggle::VideoPlaneGeometry {
        width: 1280,
        height: 720,
        scale: 2.0,
    };

#[test]
fn leaving_fullscreen_replays_the_allocation_the_acknowledgement_hold_deferred() {
    use fullscreen_toggle::{FullscreenToggle, GeometryDisposition};

    // Fullscreen playback. Nothing is outstanding, so the native plane tracks
    // the widget allocation directly.
    let mut toggle = FullscreenToggle::new(true);
    assert_eq!(
        toggle.offer_geometry(FULLSCREEN_PLANE),
        GeometryDisposition::Apply(FULLSCREEN_PLANE)
    );

    // Taking a screenshot and revealing its toast does not touch the fullscreen
    // policy, so the plane is still free to follow its allocation.
    assert_eq!(
        toggle.offer_geometry(FULLSCREEN_PLANE),
        GeometryDisposition::Apply(FULLSCREEN_PLANE)
    );

    // The exit. GTK reports the restored allocation before the compositor
    // confirms the toplevel state change, so it is deferred rather than applied
    // against a surface the compositor has not resized yet.
    toggle.request(false);
    assert_eq!(
        toggle.offer_geometry(RESTORED_PLANE),
        GeometryDisposition::Held
    );

    // The acknowledgement replays it. This is the defect from issue #628: the
    // deferred allocation used to be discarded outright, leaving the native
    // plane at the oversized fullscreen geometry after the window was restored.
    toggle.observe(false);
    assert!(!toggle.transition_pending());
    assert_eq!(toggle.release_held_geometry(), Some(RESTORED_PLANE));
    assert_eq!(toggle.release_held_geometry(), None);
}

#[test]
fn a_compositor_that_never_acknowledges_cannot_freeze_the_native_plane() {
    use fullscreen_toggle::{AckTimeout, FullscreenToggle, GeometryDisposition};

    // The compositor refuses the leave: no `fullscreened` notify will ever
    // arrive, so only the bounded timer can release the hold. The first
    // deadline re-issues the request once; the second releases the hold.
    let mut toggle = FullscreenToggle::new(true);
    let generation = toggle.request(false);
    assert_eq!(
        toggle.offer_geometry(RESTORED_PLANE),
        GeometryDisposition::Held
    );

    assert_eq!(
        toggle.settle_timed_out_request(generation, true),
        AckTimeout::RetryRequest {
            is_fullscreen: false
        }
    );
    assert!(toggle.transition_pending());
    assert_eq!(
        toggle.settle_timed_out_request(generation, true),
        AckTimeout::ForceReleased {
            geometry: Some(RESTORED_PLANE)
        }
    );
    assert!(!toggle.transition_pending());
    // Intent is resynced from the window's own state, and later allocations are
    // applied again instead of being swallowed for the window's lifetime.
    assert!(toggle.intended());
    assert_eq!(
        toggle.offer_geometry(FULLSCREEN_PLANE),
        GeometryDisposition::Apply(FULLSCREEN_PLANE)
    );
}

#[test]
fn the_fullscreen_acknowledgement_hold_is_bounded_to_a_perceptible_ceiling() {
    // Long enough to cover a normal compositor round-trip, short enough that a
    // refused request does not leave stale geometry on screen.
    assert!(FULLSCREEN_ACK_TIMEOUT >= Duration::from_millis(250));
    assert!(FULLSCREEN_ACK_TIMEOUT <= Duration::from_millis(500));
    // A timed-out request is re-issued at most once, so even a compositor that
    // refuses fullscreen outright settles windowed within two timer periods —
    // still a perceptible bound, never an indefinite hold.
    assert!(2 * FULLSCREEN_ACK_TIMEOUT <= Duration::from_millis(1000));
}

#[test]
fn a_rapid_fullscreen_reversal_keeps_the_native_plane_held() {
    use fullscreen_toggle::{FullscreenAction, FullscreenToggle, GeometryDisposition};

    // Enter then leave, faster than one compositor round-trip. The intent lands
    // back on its starting value, which a plain intended-vs-acknowledged
    // comparison reads as "settled" while two transitions are still in flight.
    let mut toggle = FullscreenToggle::new(false);
    assert_eq!(toggle.toggle(), FullscreenAction::Enter);
    assert_eq!(toggle.toggle(), FullscreenAction::Leave);
    assert!(toggle.transition_pending());
    assert_eq!(
        toggle.offer_geometry(FULLSCREEN_PLANE),
        GeometryDisposition::Held
    );

    // The acknowledgement of the *enter* must neither release the hold nor drag
    // the intent back to fullscreen behind the user's newer leave.
    toggle.observe(true);
    assert!(toggle.transition_pending());
    assert!(!toggle.intended());

    toggle.observe(false);
    assert!(!toggle.transition_pending());
    assert!(!toggle.intended());
}

#[test]
fn an_interactive_toast_outlives_a_plain_confirmation() {
    // The reveal-in-file-manager button has to stay clickable, so an
    // interactive toast outlives a plain confirmation.
    assert!(INTERACTIVE_TOAST_DWELL > TOAST_DWELL);
}

#[test]
fn settings_shell_matches_windows_reference_geometry() {
    assert_eq!(SETTINGS_REFERENCE_WIDTH, 760);
    // The height a Settings window opens at before its page exists lives in the shared
    // policy, because the height it settles on is the page's own (issue #711).
    let policy = companion_window_core::companion_window_policy(CompanionWindowKind::Settings);
    assert_eq!(policy.natural_size.width, SETTINGS_REFERENCE_WIDTH);
    assert_eq!(policy.natural_size.height, 560);
    assert_eq!(SETTINGS_TITLEBAR_HEIGHT, 42);
    assert_eq!(SETTINGS_RAIL_WIDTH, 192);
    assert_eq!(SETTINGS_CONTENT_WIDTH, 568);
    assert_eq!(
        SETTINGS_RAIL_WIDTH + SETTINGS_CONTENT_WIDTH,
        SETTINGS_REFERENCE_WIDTH
    );
    assert_eq!(CAPTIONLESS_DRAG_HEIGHT, 42);
}

#[test]
fn settings_natural_height_is_capped_inside_the_monitor() {
    assert_eq!(settings_window_height_cap_for_monitor(1080), 1032);
    assert_eq!(settings_window_height_cap_for_monitor(900), 852);
    assert_eq!(settings_window_height_cap_for_monitor(648), 600);
    assert_eq!(settings_window_height_cap_for_monitor(32), 1);
    // The cap and the rectangle a companion window is placed inside are the same work
    // area, so a page sized to its content can never be sized over a panel.
    for monitor_height in [1080, 900, 648, 2160] {
        assert_eq!(
            companion_window_work_area_for_monitor(gdk::Rectangle::new(0, 0, 1920, monitor_height))
                .height,
            settings_window_height_cap_for_monitor(monitor_height)
        );
    }
}

#[test]
fn x11_requests_use_the_scale_the_x_server_actually_works_in() {
    // #719 item 2: Xwayland at 1.5x reports a GTK scale of 1 while the root is physical.
    let scale = x11_request_scale((2880, 1620), (1920, 1080), 1);
    assert!((scale - 1.5).abs() < 1e-9, "{scale}");
    assert_eq!(to_x11_pixels(672, scale), 1008);
    assert_eq!(to_x11_pixels(760, scale), 1140);
    assert_eq!(from_x11_pixels(1008, scale), 672);
    // A plain X11 desktop and an integer GDK_SCALE keep the GTK scale exactly.
    assert_eq!(x11_request_scale((1920, 1080), (1920, 1080), 1), 1.0);
    assert_eq!(x11_request_scale((3840, 2160), (1920, 1080), 2), 2.0);
    // Two heads side by side: the union of the monitors, not one of them.
    assert_eq!(x11_request_scale((3200, 1080), (3200, 1080), 1), 1.0);
    // A root the monitors do not describe consistently says nothing reliable.
    assert_eq!(x11_request_scale((2560, 1080), (1920, 1080), 1), 1.0);
    assert_eq!(x11_request_scale((0, 0), (1920, 1080), 2), 2.0);
    assert_eq!(x11_request_scale((1920, 1080), (0, 0), 1), 1.0);
}

#[test]
fn the_settings_bottom_band_is_one_measurement_for_both_columns() {
    // The rail's About entry and a page footer are laid out from these numbers, so their
    // rules share a baseline. Their sum is the distance from the bottom of either column
    // to the top of its rule, and it is what the screenshot check subtracts.
    assert_eq!(SETTINGS_FOOTER_RULE_GAP, 10);
    assert_eq!(SETTINGS_FOOTER_ROW_SLOT, 36);
    assert_eq!(SETTINGS_FOOTER_BOTTOM_INSET, 12);
    assert_eq!(
        1 + SETTINGS_FOOTER_RULE_GAP + SETTINGS_FOOTER_ROW_SLOT + SETTINGS_FOOTER_BOTTOM_INSET,
        59
    );
    // The rail row is the tallest control either band carries, so the slot is exactly it:
    // a slot shorter than the row would clip it and move the rule with it.
    assert_eq!(SETTINGS_FOOTER_ROW_SLOT, SETTINGS_NAV_ROW_HEIGHT);
}

#[test]
fn about_diagnostics_contains_only_app_engine_and_host_groups() {
    let snapshot = AboutSnapshot {
        version: "0.1.0".to_owned(),
        package_version: "0.1.0-linux-alpha.113".to_owned(),
        channel: "Linux alpha".to_owned(),
        build: "abcdef0".to_owned(),
        license: "GPL-3.0-or-later".to_owned(),
        libmpv: "0.40.0".to_owned(),
        ffmpeg: "8.0".to_owned(),
        render_api: "libmpv render".to_owned(),
        graphics: "OpenGL · GTK GLArea".to_owned(),
        hwdec: "auto-safe".to_owned(),
        os: "Linux".to_owned(),
        gtk: "4.20.0".to_owned(),
        cpu: "x86_64".to_owned(),
        install: "deb".to_owned(),
        update_status: "OK Player 0.1.0-linux-alpha.113 — up to date.".to_owned(),
        build_status: "Not checked".to_owned(),
    };
    let text = about_diagnostics_text(&snapshot);
    assert!(text.contains("Build abcdef0 - Not checked"));
    assert!(!text.contains("- current"));
    assert!(text.contains("\nEngine\n"));
    assert!(text.contains("\nHost\n"));
    assert!(!text.contains("\nUpdates\n"));
    assert!(!text.contains("  Updates"));
}

#[test]
fn settings_initial_page_env_accepts_known_pages_only() {
    assert_eq!(
        normalized_settings_page(" Shortcuts "),
        Some(SettingsPage::Shortcuts)
    );
    assert_eq!(
        normalized_settings_page("UPDATES"),
        Some(SettingsPage::Updates)
    );
    assert_eq!(normalized_settings_page("about"), Some(SettingsPage::About));
    assert_eq!(normalized_settings_page("native-caption"), None);
}

#[test]
fn settings_updates_has_one_dedicated_content_owner() {
    let updates = include_str!("updates.rs");
    let advanced_page = updates
        .split_once("pub(crate) fn settings_advanced_page(")
        .expect("Advanced page")
        .1
        .split_once("pub(crate) fn settings_updates_page(")
        .expect("Updates page follows Advanced")
        .0;
    assert!(!advanced_page.contains("settings_updates_section"));

    let updates_page = updates
        .split_once("pub(crate) fn settings_updates_page(")
        .expect("dedicated Updates page")
        .1
        .split_once("pub(crate) fn settings_raw_mpv_section(")
        .expect("raw mpv section follows page constructors")
        .0;
    assert_eq!(updates_page.matches("settings_updates_section").count(), 1);

    let window = include_str!("settings_window.rs");
    let updates_builder = window
        .split_once("SettingsPage::Updates =>")
        .expect("lazy Updates page builder")
        .1
        .split_once("SettingsPage::Playback =>")
        .expect("Playback builder follows Updates")
        .0;
    assert_eq!(updates_builder.matches("settings_updates_page(").count(), 1);
    assert!(window.contains("Some(page.id())"));
    assert!(window.contains("SettingsNavIcon::Updates"));
    assert!(window.contains("search_settings(entry.text().as_str())"));
}

#[test]
fn update_decision_surfaces_are_shared_persistent_and_accessible() {
    let updates = include_str!("updates.rs");
    let window = include_str!("window.rs");
    let dialogs = include_str!("dialogs.rs");

    assert!(window.contains("persistent_update_surface("));
    assert!(window.contains("overlay.add_overlay(&update_surface)"));
    assert!(updates.contains("LinuxUpdateViewKind::Persistent"));
    assert!(updates.contains("LinuxUpdateViewKind::Settings"));
    assert!(updates.contains("refresh_linux_update_views"));
    assert!(updates.contains("gtk::Button::with_label(\"Update\")"));
    assert!(updates.contains("gtk::Button::with_label(\"Skip this version\")"));
    assert!(updates.contains("UpdateAction::InstallAnyway"));
    assert!(updates.contains("gtk::AccessibleRole::Group"));
    assert!(updates.contains("gtk::accessible::Property::Label(\"Available update actions\")"));
    assert!(updates.contains("gtk::accessible::Property::Label(\"Update OK Player\")"));
    assert!(updates.contains("gtk::accessible::Property::Label(\"Skip this update version\")"));
    assert!(!dialogs.contains("Update available"));
    assert!(!updates.contains("status_toast.show(&format!(\"Update available:"));
}

#[test]
fn media_info_preview_sample_covers_the_polished_surfaces() {
    let sample = media_info_preview_sample();

    // The visual smoke fixture must exercise both tabs and both track groups so
    // screenshots catch regressions across the complete modal.
    assert!(sample.path.is_some());
    let section_titles: Vec<&str> = sample
        .sections
        .iter()
        .map(|section| section.title.as_str())
        .collect();
    assert!(section_titles.contains(&"File"));
    assert!(section_titles.contains(&"Video"));
    assert!(section_titles.contains(&"Playback"));

    assert!(
        sample
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio)
    );
    assert!(
        sample
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Subtitle)
    );
    assert!(sample.tracks.iter().any(|track| track.external));

    // The fixture showcases both caption slots so the media surface (and its
    // screenshot) proves the primary and secondary subtitle read distinctly.
    assert!(
        sample
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Subtitle && track.detail.starts_with("Primary")),
        "media info preview should name a primary subtitle"
    );
    assert!(
        sample
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Subtitle
                && track.detail.starts_with("Secondary")),
        "media info preview should name a secondary subtitle"
    );

    let sheet = media_info_sheet(&sample, None);
    let stream_sections = &sheet.streams;
    let stream_titles: Vec<&str> = stream_sections
        .iter()
        .map(|section| section.title.as_str())
        .collect();
    assert!(!stream_titles.contains(&"Playback"));
    let video = stream_sections
        .iter()
        .find(|section| section.title == "Video")
        .expect("video stream section");
    let dynamic_range_index = video
        .rows
        .iter()
        .position(|row| row.label == "Dynamic Range")
        .expect("dynamic range row");
    assert_eq!(video.rows[dynamic_range_index + 1].label, "HDR Handling");
    assert_eq!(
        video.rows[dynamic_range_index + 1].value,
        "Automatic · engine-managed"
    );

    let stats_sections = &sheet.stats;
    let stats_titles: Vec<&str> = stats_sections
        .iter()
        .map(|section| section.title.as_str())
        .collect();
    assert_eq!(
        stats_titles,
        vec!["Decode · Render", "Live · Performance", "Display · Output"]
    );
    let decode = stats_sections
        .iter()
        .find(|section| section.title == "Decode · Render")
        .expect("decode diagnostics");
    assert!(
        decode
            .rows
            .iter()
            .any(|row| row.label == "Engine Tone Mapping")
    );
    assert!(!decode.rows.iter().any(|row| row.label == "Tone Mapping"));
}

#[test]
fn media_info_hdr_handling_is_reserved_only_for_hdr_sources() {
    let mut sample = media_info_preview_sample();
    let video = sample
        .sections
        .iter_mut()
        .find(|section| section.title == "Video")
        .expect("video section");
    let dynamic_range = video
        .rows
        .iter_mut()
        .find(|row| row.label == "Dynamic Range")
        .expect("dynamic range row");
    dynamic_range.value = "SDR".to_owned();

    let sheet = media_info_sheet(&sample, None);
    let video = sheet
        .streams
        .iter()
        .find(|section| section.title == "Video")
        .expect("video stream section");
    assert!(!video.rows.iter().any(|row| row.label == "HDR Handling"));
    assert!(
        video.rows.iter().all(|row| !row.highlight),
        "an SDR source has no accented row"
    );
}

#[test]
#[ignore = "needs a display server"]
fn video_settings_edit_preserves_an_extension_written_after_the_page_opened() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(path.clone()),
            ..PlayerState::default()
        }));
        let row = settings_hwdec_row(state, Rc::new(StatusToast::new()));
        let switches = descendants_with_class(row.upcast_ref(), "okp-settings-switch");
        let toggle = switches[0].downcast_ref::<gtk::Button>().unwrap();
        assert!(toggle.has_css_class("is-active"));

        fs::write(&path, r#"{"version":2,"extension":{"keep":true}}"#).unwrap();
        toggle.emit_clicked();

        assert!(!toggle.has_css_class("is-active"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["video"]["hwdec"], "no");
        assert_eq!(saved["extension"]["keep"], true);
    });
}

#[test]
fn hdr_settings_reservation_has_no_toggle_or_action() {
    let source = include_str!("settings_pages.rs");
    let function = source
        .split_once("pub(crate) fn settings_hdr_handling_row()")
        .expect("HDR settings row")
        .1
        .split_once("pub(crate) fn settings_shortcuts_section")
        .expect("next settings function")
        .0;

    assert!(function.contains("HDR handling"));
    assert!(function.contains("settings_label"));
    assert!(!function.contains("gtk::Switch"));
    assert!(!function.contains("gtk::Button"));
    assert!(!function.contains("connect_"));
}

#[test]
fn companion_window_geometry_clamps_natural_and_restored_sizes() {
    let work_area = window_fit::WindowRect {
        x: 0,
        y: 0,
        width: 1280,
        height: 852,
    };
    assert_eq!(
        companion_window_core::companion_window_size(
            CompanionWindowKind::MediaInfo,
            None,
            work_area,
        ),
        window_fit::WindowSize {
            width: 720,
            height: 571,
        }
    );
    assert_eq!(
        companion_window_core::companion_window_size(
            CompanionWindowKind::Settings,
            Some(window_fit::WindowSize {
                width: 1600,
                height: 1000,
            }),
            work_area,
        ),
        window_fit::WindowSize {
            width: 1280,
            height: 852,
        }
    );
}

#[test]
fn media_info_identity_is_app_owned_cairo_geometry() {
    assert_eq!(MEDIA_INFO_IDENTITY_BADGE_SIZE, 38);
    assert_eq!(MEDIA_INFO_IDENTITY_VIEWBOX_SIZE, 20.0);
    assert_eq!(MEDIA_INFO_IDENTITY_RING_RADIUS, 7.5);

    let source = include_str!("media_info.rs");
    let identity_constructor = source
        .split("fn media_info_identity()")
        .nth(1)
        .and_then(|source| source.split("fn draw_media_info_identity(").next())
        .expect("media-info identity constructor should remain inspectable");
    assert!(identity_constructor.contains("gtk::DrawingArea::new()"));
    assert!(identity_constructor.contains("set_draw_func(draw_media_info_identity)"));
    assert!(!identity_constructor.contains("from_icon_name"));
    assert!(!source.contains("help-about-symbolic"));
}

#[test]
fn media_info_window_classes_have_scoped_css() {
    let stylesheet = include_str!("css.rs");
    for class in [
        "okp-companion-window",
        "okp-companion-resize-zone",
        "okp-media-info-window",
        "okp-media-info-card",
        "okp-media-info-header",
        "okp-media-info-identity",
        "okp-media-info-title",
        "okp-media-info-subtitle",
        "okp-media-info-close",
        "okp-media-info-tabs",
        "okp-media-info-tab-strip",
        "okp-media-info-tab",
        "okp-media-info-stack",
        "okp-media-info-scroller",
        "okp-media-info-content",
        "okp-media-info-grid",
        "okp-media-info-empty",
        "okp-media-info-footer",
        "okp-media-info-path",
        "okp-media-info-copy",
        "okp-media-info-done",
    ] {
        assert!(
            stylesheet.contains(&format!(".{class}")),
            "Media Information class {class} must have window-scoped CSS"
        );
    }
    assert!(!stylesheet.contains("okp-media-info-backdrop"));
}

#[test]
fn media_info_command_uses_the_companion_window_entry_point() {
    let source = include_str!("track_popovers.rs");
    assert_eq!(
        player_commands::player_command_registry()
            .iter()
            .filter(|command| command.id == PlayerCommandId::MediaInfo)
            .count(),
        1
    );
    assert_eq!(source.matches("open_media_info_window(").count(), 1);
    assert!(source.contains("dispatch_player_command_action("));
    assert!(!source.contains("show_media_info_modal"));
    assert!(!source.contains("show_media_info_window"));
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn long_lived_surfaces_share_non_modal_single_instance_window_semantics() {
    on_gtk_thread(|| {
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        for kind in [
            CompanionWindowKind::Settings,
            CompanionWindowKind::MediaInfo,
        ] {
            assert!(existing_companion_window(&state, kind).is_none());
            let window = build_companion_window(&parent, &state, kind, "Companion");
            assert!(!window.is_modal());
            assert!(window.is_resizable());
            assert_eq!(window.transient_for().as_ref(), Some(parent.upcast_ref()));
            assert_eq!(
                existing_companion_window(&state, kind).as_ref(),
                Some(&window)
            );
            window.emit_by_name::<bool>("close-request", &[]);
            assert_eq!(
                existing_companion_window(&state, kind).is_some(),
                kind == CompanionWindowKind::Settings
            );
            assert!(!window.is_visible());
        }
        close_companion_windows(&state);
        assert!(existing_companion_window(&state, CompanionWindowKind::Settings).is_none());
        parent.close();
    });
}

#[test]
fn command_confirmations_and_file_pickers_remain_modal() {
    let dialogs = include_str!("dialogs.rs");
    let subtitle_search = include_str!("track_popovers.rs");

    assert!(dialogs.matches(".modal(true)").count() >= 5);
    assert!(dialogs.matches("dialog.set_modal(true)").count() >= 4);
    assert!(subtitle_search.contains(".modal(true)"));
}

#[test]
fn media_info_preview_accents_only_the_active_hdr_row() {
    let sheet = media_info_sheet(&media_info_preview_sample(), None);
    let accented: Vec<&str> = sheet
        .streams
        .iter()
        .chain(&sheet.stats)
        .flat_map(|section| &section.rows)
        .filter(|row| row.highlight)
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(accented, ["Dynamic Range"]);
}

#[test]
fn mpris_snapshot_reports_stopped_without_media() {
    let snapshot = MprisSnapshot::default();

    assert_eq!(snapshot.playback_status(), "Stopped");
    assert!(!snapshot.has_media);
    assert_eq!(snapshot.position_us, 0);
}

#[test]
fn mpris_metadata_contains_core_track_fields() {
    let snapshot = MprisSnapshot {
        has_media: true,
        paused: false,
        position_us: 1_000_000,
        duration_us: Some(30_000_000),
        volume: 1.0,
        can_go_next: true,
        can_go_previous: true,
        title: "subtest.mkv".to_owned(),
        uri: Some("file:///tmp/subtest.mkv".to_owned()),
        art_url: Some("file:///tmp/subtest.jpg".to_owned()),
        ..MprisSnapshot::default()
    };

    let metadata = mpris_metadata(&snapshot);

    assert_eq!(snapshot.playback_status(), "Playing");
    assert!(metadata.contains_key("mpris:trackid"));
    assert_eq!(
        metadata
            .get("mpris:length")
            .and_then(|length| i64::try_from(length.clone()).ok()),
        Some(30_000_000),
        "microseconds"
    );
    assert!(metadata.contains_key("xesam:title"));
    assert!(metadata.contains_key("xesam:url"));
    assert!(metadata.contains_key("mpris:artUrl"));
}

#[test]
fn mpris_invalidations_cover_shell_state_without_position_spam() {
    let previous = MprisSnapshot::default();
    let next = MprisSnapshot {
        has_media: true,
        paused: false,
        position_us: 1_000_000,
        duration_us: Some(30_000_000),
        volume: 0.75,
        can_go_next: true,
        can_go_previous: true,
        title: "subtest.mkv".to_owned(),
        uri: Some("file:///tmp/subtest.mkv".to_owned()),
        ..MprisSnapshot::default()
    };

    let invalidated = mpris_invalidated_properties(&previous, &next);

    assert!(invalidated.contains(&"PlaybackStatus"));
    assert!(invalidated.contains(&"Metadata"));
    assert!(invalidated.contains(&"CanPlay"));
    assert!(invalidated.contains(&"CanPause"));
    assert!(invalidated.contains(&"CanSeek"));
    assert!(invalidated.contains(&"CanGoNext"));
    assert!(invalidated.contains(&"CanGoPrevious"));
    assert!(invalidated.contains(&"Volume"));
    assert!(!invalidated.contains(&"Position"));

    let moved = MprisSnapshot {
        position_us: 2_000_000,
        ..next.clone()
    };

    assert!(mpris_invalidated_properties(&next, &moved).is_empty());
}

#[test]
fn mpris_metadata_invalidates_when_art_url_changes() {
    let previous = MprisSnapshot {
        has_media: true,
        paused: false,
        position_us: 1_000_000,
        duration_us: Some(30_000_000),
        title: "song.flac".to_owned(),
        uri: Some("file:///tmp/song.flac".to_owned()),
        art_url: Some("file:///tmp/old-cover.jpg".to_owned()),
        ..MprisSnapshot::default()
    };
    let next = MprisSnapshot {
        art_url: Some("file:///tmp/new-cover.jpg".to_owned()),
        ..previous.clone()
    };

    assert_eq!(
        mpris_invalidated_properties(&previous, &next),
        vec!["Metadata"]
    );
}

#[test]
fn mpris_sidecar_art_prefers_same_named_image() {
    let root = unique_temp_dir("okp-mpris-art-same-name");
    let media = root.path().join("Track 01.flac");
    let folder_cover = root.path().join("cover.jpg");
    let same_named = root.path().join("Track 01.png");
    fs::write(&media, []).expect("test media should be written");
    write_jpeg_header(&folder_cover);
    write_png_header(&same_named);

    assert_eq!(mpris_sidecar_art_path(&media), Some(same_named.clone()));
    assert_eq!(
        mpris_sidecar_art_url(&media),
        Some(local_file_uri(&same_named))
    );

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_sidecar_art_uses_folder_priority_and_skips_junk() {
    let root = unique_temp_dir("okp-mpris-art-folder");
    let media = root.path().join("Episode 1.mkv");
    let bad_cover = root.path().join("cover.jpg");
    let folder_cover = root.path().join("folder.jpg");
    let poster = root.path().join("poster.png");
    fs::write(&media, []).expect("test media should be written");
    fs::write(&bad_cover, []).expect("junk cover should be written");
    write_jpeg_header(&folder_cover);
    write_png_header(&poster);

    assert_eq!(mpris_sidecar_art_path(&media), Some(folder_cover));

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_local_art_prefers_sidecar_before_embedded_art() {
    let root = unique_temp_dir("okp-mpris-art-sidecar-first");
    let media = root.path().join("Song.flac");
    let sidecar = root.path().join("Song.jpg");
    fs::write(&media, b"not a real flac").expect("test media should be written");
    write_jpeg_header(&sidecar);

    assert_eq!(mpris_local_art_url(&media), Some(local_file_uri(&sidecar)));

    let key = mpris_embedded_art_cache_key(&media).expect("media key should be available");
    let cache = MPRIS_EMBEDDED_ART_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    assert!(
        !cache
            .lock()
            .expect("embedded art cache should lock")
            .contains_key(&key)
    );

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_embedded_art_is_audio_only() {
    let root = unique_temp_dir("okp-mpris-art-video-skip");
    let media = root.path().join("Movie.mkv");
    fs::write(&media, b"not a real video").expect("test media should be written");

    assert_eq!(mpris_embedded_art_url(&media), None);
    // A song has no answer at first either: its picture is still being read. A video never is.
    let key = mpris_embedded_art_cache_key(&media).expect("media key should be available");
    let cache = MPRIS_EMBEDDED_ART_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    assert!(
        !cache
            .lock()
            .expect("embedded art cache should lock")
            .contains_key(&key)
    );

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_embedded_art_cache_path_changes_when_media_changes() {
    let root = unique_temp_dir("okp-mpris-art-cache-key");
    let media = root.path().join("Song.flac");
    let cache_dir = root.path().join("cache");
    fs::write(&media, [1_u8]).expect("test media should be written");
    let before = mpris_embedded_art_cache_key(&media).expect("cache key should resolve");

    fs::write(&media, [1_u8, 2_u8]).expect("test media should be updated");
    let after = mpris_embedded_art_cache_key(&media).expect("updated cache key should resolve");

    assert_ne!(before.len, after.len);
    assert_ne!(
        mpris_embedded_art_cache_path_in_dir(&before, &cache_dir),
        mpris_embedded_art_cache_path_in_dir(&after, &cache_dir)
    );

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_app_icon_art_fallback_is_available_in_dev_tree() {
    let path = mpris_app_icon_art_path().expect("app icon should resolve in dev or installed tree");

    assert!(path.is_file());
    assert!(mpris_app_icon_art_url().is_some());
}

#[test]
fn nfo_title_projects_only_to_the_current_local_item() {
    let current = PathBuf::from("/media/Movie.mkv");
    let other = PlaylistItem::Local(PathBuf::from("/media/Bonus.mkv"));
    let current_item = PlaylistItem::Local(current.clone());
    let state = PlayerState {
        current_file: Some(current),
        current_nfo_title: okp_core::nfo_metadata::NfoTitleState::Resolved(Some(
            "Curated Movie Title".to_owned(),
        )),
        ..PlayerState::default()
    };

    assert_eq!(current_media_title(&state), "Curated Movie Title");
    assert_eq!(
        playlist_item_title(&state, &current_item),
        "Curated Movie Title"
    );
    assert_eq!(playlist_item_title(&state, &other), "Bonus.mkv");
}

#[test]
fn nfo_results_require_matching_generation_and_path() {
    let result = NfoTitleResult {
        source_generation: 7,
        media_path: PathBuf::from("/media/Movie.mkv"),
        title: Some("Curated Movie Title".to_owned()),
    };

    assert!(nfo_result_matches(
        &result,
        7,
        Some(Path::new("/media/Movie.mkv"))
    ));
    assert!(!nfo_result_matches(
        &result,
        8,
        Some(Path::new("/media/Movie.mkv"))
    ));
    assert!(!nfo_result_matches(
        &result,
        7,
        Some(Path::new("/media/Other.mkv"))
    ));
    assert!(!nfo_result_matches(&result, 7, None));
}

#[test]
fn nfo_job_reads_same_basename_sidecar_off_thread() {
    let root = unique_temp_dir("okp-linux-nfo-job");
    let media = root.path().join("Movie.mkv");
    fs::write(&media, b"media").expect("test media should be written");
    fs::write(
        root.path().join("Movie.nfo"),
        b"<movie><title>Curated Movie Title</title></movie>",
    )
    .expect("test nfo should be written");

    let jobs = NfoTitleJobs::default();
    jobs.resolve(11, media.clone());
    let result = jobs
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should return the local sidecar result");

    assert_eq!(result.source_generation, 11);
    assert_eq!(result.media_path, media);
    assert_eq!(result.title.as_deref(), Some("Curated Movie Title"));

    root.close().expect("test folder should be removed");
}

#[test]
fn source_changes_reset_nfo_state_before_async_resolution() {
    let state = Rc::new(RefCell::new(PlayerState {
        current_nfo_title: okp_core::nfo_metadata::NfoTitleState::Resolved(Some(
            "Old Title".to_owned(),
        )),
        ..PlayerState::default()
    }));

    let path = PathBuf::from("/media/Movie.mkv");
    remember_loaded_media_source(&state, path.clone());
    assert_eq!(
        state.borrow().current_nfo_title,
        okp_core::nfo_metadata::NfoTitleState::Pending
    );

    remember_loaded_url(&state, "https://example.com/live.m3u8".to_owned());
    assert_eq!(
        state.borrow().current_nfo_title,
        okp_core::nfo_metadata::NfoTitleState::NotApplicable
    );
}

#[test]
fn mpris_tracklist_window_limits_context_around_current_track() {
    assert_eq!(mpris_tracklist_window(3, 1), (0, 3));
    assert_eq!(
        mpris_tracklist_window(30, 0),
        (0, MPRIS_TRACKLIST_CONTEXT_LIMIT)
    );
    assert_eq!(
        mpris_tracklist_window(30, 25),
        (9, 9 + MPRIS_TRACKLIST_CONTEXT_LIMIT)
    );
}

#[test]
fn mpris_tracklist_metadata_uses_current_track_id() {
    let root = unique_temp_dir("okp-mpris-tracklist");
    let first = root.path().join("Episode 1.mkv");
    let second = root.path().join("Episode 2.mkv");
    let third = root.path().join("Episode 3.mkv");
    fs::write(&first, []).expect("test media should be written");
    fs::write(&second, []).expect("test media should be written");
    fs::write(&third, []).expect("test media should be written");

    let mut state = PlayerState {
        current_file: Some(second.clone()),
        current_nfo_title: okp_core::nfo_metadata::NfoTitleState::Resolved(Some(
            "Episode Two Curated".to_owned(),
        )),
        playlist: test_playlist(
            vec![
                PlaylistItem::Local(first.clone()),
                PlaylistItem::Local(second.clone()),
                PlaylistItem::Local(third.clone()),
            ],
            Some(&PlaylistItem::Local(second.clone())),
            false,
        ),
        ..PlayerState::default()
    };

    let (tracks, current) = mpris_tracklist_from_state(&state, Some(42_000_000));
    assert_eq!(current, Some(tracks[1].id.clone()));

    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[1].title, "Episode Two Curated");
    assert_eq!(tracks[1].duration_us, Some(42_000_000));
    assert_eq!(
        mpris_tracklist_target_for_id(&state, tracks[1].id.as_str()),
        Some((1, PlaylistItem::Local(second.clone())))
    );

    let snapshot = mpris_snapshot_from_state(&state, None);
    assert_eq!(snapshot.title, "Episode Two Curated");
    assert_eq!(snapshot.current_track_id, Some(snapshot.track_id.clone()));
    assert!(snapshot.tracklist_track_ids().contains(&snapshot.track_id));
    assert!(mpris_metadata(&snapshot).contains_key("mpris:trackid"));
    assert!(mpris_track_metadata(&tracks[1]).contains_key("mpris:trackid"));

    state.current_file = Some(third);
    state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::NotApplicable;
    let moved = mpris_snapshot_from_state(&state, None);
    assert_ne!(snapshot.current_track_id, moved.current_track_id);
    assert!(mpris_tracklist_replaced_signal(&snapshot, &moved).is_some());
    assert!(mpris_tracklist_invalidated_properties(&snapshot, &moved).is_empty());

    root.close().expect("test folder should be removed");
}

#[test]
fn mpris_tracklist_replaced_invalidates_tracks_when_playlist_changes() {
    let first = PlaylistItem::Url("https://example.test/one.mp3".to_owned());
    let second = PlaylistItem::Url("https://example.test/two.mp3".to_owned());
    let previous = MprisSnapshot {
        tracklist: vec![MprisTrack {
            id: mpris_tracklist_id_for_item(0, &first),
            title: first.display_name(),
            uri: mpris_playlist_item_uri(&first),
            duration_us: None,
            art_url: None,
        }],
        current_track_id: Some(mpris_tracklist_id_for_item(0, &first)),
        ..MprisSnapshot::default()
    };
    let next = MprisSnapshot {
        tracklist: vec![
            previous.tracklist[0].clone(),
            MprisTrack {
                id: mpris_tracklist_id_for_item(1, &second),
                title: second.display_name(),
                uri: mpris_playlist_item_uri(&second),
                duration_us: None,
                art_url: None,
            },
        ],
        ..previous.clone()
    };

    assert_eq!(
        mpris_tracklist_invalidated_properties(&previous, &next),
        vec!["Tracks"]
    );
    let (tracks, current_track) =
        mpris_tracklist_replaced_signal(&previous, &next).expect("playlist should change");
    assert_eq!(tracks.len(), 2);
    assert_eq!(Some(current_track), previous.current_track_id);
}

#[test]
fn mpris_seeked_signal_tracks_large_position_jumps_only() {
    let previous = MprisSnapshot {
        has_media: true,
        paused: false,
        position_us: 1_000_000,
        duration_us: Some(30_000_000),
        volume: 1.0,
        can_go_next: false,
        can_go_previous: false,
        title: "subtest.mkv".to_owned(),
        uri: Some("file:///tmp/subtest.mkv".to_owned()),
        ..MprisSnapshot::default()
    };

    let normal_tick = MprisSnapshot {
        position_us: previous.position_us + 200_000,
        ..previous.clone()
    };
    assert_eq!(mpris_seeked_position(&previous, &normal_tick), None);

    let seek_jump = MprisSnapshot {
        position_us: previous.position_us + 5_000_000,
        ..previous.clone()
    };
    assert_eq!(
        mpris_seeked_position(&previous, &seek_jump),
        Some(6_000_000)
    );

    let different_media = MprisSnapshot {
        position_us: 0,
        title: "other.mkv".to_owned(),
        uri: Some("file:///tmp/other.mkv".to_owned()),
        ..previous.clone()
    };
    assert_eq!(mpris_seeked_position(&previous, &different_media), None);
}

#[test]
fn mpris_track_transition_seek_resets_position_when_metadata_changes() {
    let previous = MprisSnapshot {
        has_media: true,
        position_us: 95_000_000,
        uri: Some("https://www.youtube.com/watch?v=aaaaaaaaaa1".to_owned()),
        ..MprisSnapshot::default()
    };
    let mut next = MprisSnapshot {
        has_media: true,
        position_us: 95_000_000,
        uri: Some("https://www.youtube.com/watch?v=aaaaaaaaaa2".to_owned()),
        ..MprisSnapshot::default()
    };
    assert_eq!(
        mpris_track_transition_seek(&previous, &mut next),
        Some(0),
        "a new track must not reuse the previous position"
    );
    assert_eq!(next.position_us, 0);
}

#[test]
fn mpris_track_transition_ignores_a_renumbered_tracklist_id_for_the_same_source() {
    let previous = MprisSnapshot {
        has_media: true,
        position_us: 95_000_000,
        source_generation: 4,
        track_id: OwnedObjectPath::try_from("/com/okplayer/track/t3_abc").unwrap(),
        uri: Some("https://www.youtube.com/watch?v=aaaaaaaaaa2".to_owned()),
        ..MprisSnapshot::default()
    };
    // An item inserted above the playing one: same source, new index-based id.
    let mut renumbered = MprisSnapshot {
        position_us: 95_200_000,
        track_id: OwnedObjectPath::try_from("/com/okplayer/track/t4_abc").unwrap(),
        ..previous.clone()
    };
    assert_eq!(
        mpris_track_transition_seek(&previous, &mut renumbered),
        None
    );
    assert_eq!(renumbered.position_us, 95_200_000);
}

#[test]
fn mpris_track_transition_resets_when_a_new_source_of_the_same_page_loads() {
    // A repeated entry of the same video: same URI, but another source loaded.
    let previous = MprisSnapshot {
        has_media: true,
        position_us: 95_000_000,
        source_generation: 4,
        uri: Some("https://www.youtube.com/watch?v=aaaaaaaaaa2".to_owned()),
        ..MprisSnapshot::default()
    };
    let mut next = MprisSnapshot {
        source_generation: 5,
        ..previous.clone()
    };
    assert_eq!(mpris_track_transition_seek(&previous, &mut next), Some(0));
    assert_eq!(next.position_us, 0);
}

#[test]
fn mpris_volume_setter_maps_to_mpv_percent_range() {
    assert_eq!(mpris_volume_to_mpv_percent(0.0), Some(0.0));
    assert_eq!(mpris_volume_to_mpv_percent(0.42), Some(42.0));
    assert_eq!(mpris_volume_to_mpv_percent(1.0), Some(100.0));
    assert_eq!(mpris_volume_to_mpv_percent(2.0), Some(130.0));
    assert_eq!(mpris_volume_to_mpv_percent(-1.0), Some(0.0));
    assert_eq!(mpris_volume_to_mpv_percent(f64::NAN), None);
    assert_eq!(mpris_volume_to_mpv_percent(f64::INFINITY), None);
}

#[test]
fn mpris_play_mode_properties_follow_player_state() {
    assert_eq!(mpris_loop_status(RepeatMode::Off), "None");
    assert_eq!(mpris_loop_status(RepeatMode::One), "Track");
    assert_eq!(mpris_loop_status(RepeatMode::All), "Playlist");
    assert_eq!(mpris_repeat_mode("None"), Some(RepeatMode::Off));
    assert_eq!(mpris_repeat_mode("Track"), Some(RepeatMode::One));
    assert_eq!(mpris_repeat_mode("Playlist"), Some(RepeatMode::All));
    assert_eq!(mpris_repeat_mode("bad"), None);

    let previous = MprisSnapshot::default();
    let next = MprisSnapshot {
        rate: 1.25,
        repeat_mode: RepeatMode::All,
        shuffle: true,
        ..MprisSnapshot::default()
    };
    let invalidated = mpris_invalidated_properties(&previous, &next);

    assert!(invalidated.contains(&"Rate"));
    assert!(invalidated.contains(&"LoopStatus"));
    assert!(invalidated.contains(&"Shuffle"));
}

#[test]
fn mpris_rate_setter_maps_to_supported_speed_range() {
    assert_eq!(mpris_rate_to_mpv_speed(0.1), Some(0.25));
    assert_eq!(mpris_rate_to_mpv_speed(1.25), Some(1.25));
    assert_eq!(mpris_rate_to_mpv_speed(9.0), Some(4.0));
    assert_eq!(mpris_rate_to_mpv_speed(f64::NAN), None);
    assert_eq!(mpris_rate_to_mpv_speed(f64::INFINITY), None);
}

#[test]
#[ignore = "needs a display server"]
fn advanced_settings_edit_preserves_an_extension_written_after_the_page_opened() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(path.clone()),
            ..PlayerState::default()
        }));
        let section = settings_raw_mpv_section(state, Rc::new(StatusToast::new()));
        let editors = descendants_with_class(section.upcast_ref(), "okp-mpv-conf-editor");
        let editor = editors[0].downcast_ref::<gtk::TextView>().unwrap();
        editor.buffer().set_text("profile=gpu-hq");
        let apply = descendants_with_class(section.upcast_ref(), "okp-settings-button")
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some("Apply"))
            .expect("Apply button");

        fs::write(&path, r#"{"version":2,"extension":{"keep":true}}"#).unwrap();
        apply.emit_clicked();

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["advanced"]["mpv_conf"], "profile=gpu-hq");
        assert_eq!(saved["extension"]["keep"], true);
    });
}

#[test]
fn raw_mpv_config_parser_accepts_key_value_lines() {
    assert_eq!(
        parse_raw_mpv_config(
            "\
# comment
scale=ewa_lanczossharp
--profile=gpu-hq
script-opts=osc-layout=bottombar
"
        ),
        Ok(vec![
            ("scale".to_owned(), "ewa_lanczossharp".to_owned()),
            ("profile".to_owned(), "gpu-hq".to_owned()),
            ("script-opts".to_owned(), "osc-layout=bottombar".to_owned()),
        ])
    );
}

#[test]
fn raw_mpv_config_parser_reports_missing_value_separator_line() {
    let error =
        parse_raw_mpv_config("scale=ewa\nbad line\nprofile=gpu-hq").expect_err("line should fail");

    assert_eq!(error.line, 2);
    assert!(error.message.contains("key=value"));
}

#[test]
fn raw_mpv_config_parser_rejects_invalid_names() {
    let error = parse_raw_mpv_config("script/opts=value").expect_err("name should fail");

    assert_eq!(error.line, 1);
    assert!(error.message.contains("Option names"));
}

#[test]
fn raw_mpv_config_parser_rejects_protected_options() {
    let error = parse_raw_mpv_config("--vo=gpu").expect_err("vo should be managed");

    assert_eq!(error.line, 1);
    assert!(error.message.contains("managed by OK Player"));

    assert!(parse_raw_mpv_config("VO=gpu").is_err());

    for option in [
        "sub-scale=1.4",
        "sub-pos=90",
        "sub-ass-override=force",
        "secondary-sub-ass-override=strip",
        "sub-border-style=background-box",
        "SUB-BACK-COLOR=0/0/0/0.7",
        "sub-outline-size=6",
        "sub-shadow-color=#000000",
    ] {
        let error = parse_raw_mpv_config(option).expect_err("subtitle option should be managed");
        assert!(error.message.contains("managed by OK Player"));
    }
}

#[test]
fn raw_mpv_config_parser_rejects_window_dragging_override() {
    // The embedded video plane has no toplevel; letting a user config turn
    // mpv's own window dragging back on reintroduces the NULL dereference that
    // killed the process on every non-OSC drag (#627).
    for line in [
        "window-dragging=yes",
        "--window-dragging=yes",
        "WINDOW-DRAGGING=no",
    ] {
        let error =
            parse_raw_mpv_config(line).expect_err("window dragging must stay managed by the shell");
        assert!(
            error.message.contains("managed by OK Player"),
            "unexpected message for {line}: {}",
            error.message
        );
    }

    // A config that does not touch it still parses, so the escape hatch keeps working.
    let options = parse_raw_mpv_config("profile=gpu-hq").expect("unrelated options stay allowed");
    assert_eq!(options, vec![("profile".to_owned(), "gpu-hq".to_owned())]);
}

#[test]
fn raw_mpv_config_parser_rejects_nul_values() {
    let error = parse_raw_mpv_config("profile=gpu-hq\0").expect_err("nul should fail");

    assert_eq!(error.line, 1);
    assert!(error.message.contains("NUL"));
}

#[test]
fn configured_mpv_conf_skips_only_the_refused_line() {
    // #770: one line the shell refuses used to drop the whole block, the
    // unrelated log-file included, without telling anyone.
    let mut state = PlayerState::default();
    state.settings.set_raw_mpv_config(
        "log-file=/var/log/okp-mpv.log\nvo=gpu-next\nbad line\nmsg-level=all=v",
    );

    assert_eq!(
        crate::mpv_bridge::configured_raw_mpv_options(&state.settings),
        vec![
            ("log-file".to_owned(), "/var/log/okp-mpv.log".to_owned()),
            ("msg-level".to_owned(), "all=v".to_owned()),
        ]
    );
}

#[test]
fn configured_x_load_yields_to_advanced_ytdl_format() {
    let mut state = PlayerState::default();
    state
        .settings
        .set_raw_mpv_config("cache=yes\n--ytdl-format=worstvideo+worstaudio/worst\n");

    assert_eq!(
        configured_url_load_options(&state.settings, "https://x.com/user/status/1").ytdl_format(),
        Some("worstvideo+worstaudio/worst")
    );
    assert_eq!(
        configured_url_load_options(
            &PlayerState::default().settings,
            "https://x.com/user/status/1",
        )
        .ytdl_format(),
        Some(network_media::X_TWITTER_YTDL_FORMAT)
    );
}

#[test]
fn desktop_mime_parser_keeps_registered_types() {
    let desktop_entry = "\
[Desktop Entry]
Name=OK Player
MimeType=video/mp4;video/x-matroska;audio/flac;
";

    assert_eq!(
        parse_desktop_mime_types(desktop_entry),
        vec![
            "video/mp4".to_owned(),
            "video/x-matroska".to_owned(),
            "audio/flac".to_owned(),
        ]
    );
    assert_eq!(count_registered_key_media_mimes(desktop_entry), 3);
}

#[test]
fn default_app_match_is_exact_desktop_id() {
    assert!(default_app_matches_ok_player(
        "com.befeast.okplayer.desktop"
    ));
    assert!(!default_app_matches_ok_player("vlc.desktop"));
    assert!(!default_app_matches_ok_player("com.befeast.okplayer"));
}

#[test]
fn desktop_scheme_parser_detects_reserved_ok_player_scheme() {
    let with_scheme = "\
[Desktop Entry]
MimeType=video/mp4;x-scheme-handler/ok-player;
";
    let without_scheme = "\
[Desktop Entry]
MimeType=video/mp4;audio/flac;
";
    assert!(desktop_registers_uri_scheme(with_scheme));
    assert!(!desktop_registers_uri_scheme(without_scheme));
}

#[test]
fn packaged_desktop_entry_advertises_reserved_scheme() {
    // The installed .deb ships this desktop file; if it stops advertising the reserved
    // scheme, `xdg-open ok-player://…` no longer routes to OK Player (PRD §13.4).
    let desktop = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packaging/linux/com.befeast.okplayer.desktop"),
    )
    .expect("packaged desktop entry should be readable");
    assert!(
        desktop_registers_uri_scheme(&desktop),
        "desktop entry MimeType must include {LINUX_URI_SCHEME_MIME}"
    );
    assert!(
        desktop.contains("Exec=ok-player %U"),
        "Exec must pass URIs (%U) so the scheme handler receives the request"
    );
}

fn uri_scheme_state(advertised: bool, handling: bool, default: Option<bool>) -> UriSchemeState {
    UriSchemeState {
        advertised,
        handling,
        default,
    }
}

#[test]
fn uri_scheme_row_reflects_toggle_registration_and_default_handler() {
    // Not advertised by an installed desktop entry: nothing routes links to OK Player.
    for (handling, default) in [(true, Some(true)), (false, None), (true, None)] {
        assert!(matches!(
            uri_scheme_state(false, handling, default).row_content(),
            ("Missing", _, IntegrationStatus::Bad)
        ));
    }
    // Turned off in Settings, and xdg-mime does not name OK Player either.
    for default in [None, Some(false)] {
        assert!(matches!(
            uri_scheme_state(true, false, default).row_content(),
            ("Off", _, IntegrationStatus::Warning)
        ));
    }
    // Turned off, but xdg-mime still names OK Player: the row must not claim the links are gone.
    let (value, detail, status) = uri_scheme_state(true, false, Some(true)).row_content();
    assert!(matches!(
        (value, status),
        ("Partly off", IntegrationStatus::Warning)
    ));
    assert!(
        detail.contains("xdg-mime still names OK Player") && detail.contains("xdg-open"),
        "{detail}"
    );
    assert!(matches!(
        uri_scheme_state(true, true, Some(true)).row_content(),
        ("Default", _, IntegrationStatus::Good)
    ));
    // Another application takes the links: Make Default is the way back.
    let (value, detail, status) = uri_scheme_state(true, true, Some(false)).row_content();
    assert!(matches!(
        (value, status),
        ("Registered", IntegrationStatus::Warning)
    ));
    assert!(detail.contains("Make Default"), "{detail}");
    assert!(matches!(
        uri_scheme_state(true, true, None).row_content(),
        ("Registered", _, IntegrationStatus::Good)
    ));
}

#[test]
fn copy_diagnostics_reports_contract_handling_and_registration() {
    for (state, expected) in [
        (
            uri_scheme_state(true, true, Some(true)),
            "v1, handling on; registered (default)",
        ),
        (
            uri_scheme_state(true, true, Some(false)),
            "v1, handling on; registered (not default)",
        ),
        (
            uri_scheme_state(true, true, None),
            "v1, handling on; registered (default unknown)",
        ),
        // Off removes the association for GIO, but xdg-mime ignores that and still names OK
        // Player, so xdg-open on a desktop it does not recognise still reaches the player.
        (
            uri_scheme_state(true, false, Some(true)),
            "v1, handling off; still reachable via xdg-mime",
        ),
        (
            uri_scheme_state(true, false, Some(false)),
            "v1, handling off; missing",
        ),
        (
            uri_scheme_state(true, false, None),
            "v1, handling off; missing",
        ),
        (
            uri_scheme_state(false, true, Some(true)),
            "v1, handling on; missing",
        ),
    ] {
        assert_eq!(state.diagnostics(), expected, "{state:?}");
    }

    let snapshot = LinuxIntegrationSnapshot {
        desktop_entry_path: None,
        registered_key_mimes: 0,
        default_key_mimes: None,
        uri_scheme: uri_scheme_state(true, true, Some(false)),
        xdg_mime_available: true,
        update_desktop_database_available: false,
    };
    let report = linux_integration_diagnostics(&snapshot);
    assert!(
        report
            .lines()
            .any(|line| line
                == "URI scheme (ok-player://): v1, handling on; registered (not default)"),
        "{report}"
    );
}

#[test]
fn make_default_claims_the_scheme_only_while_link_handling_is_on() {
    let on = default_app_mime_types(true);
    let off = default_app_mime_types(false);
    for mime in LINUX_KEY_MEDIA_MIME_TYPES {
        assert!(on.contains(mime) && off.contains(mime), "{mime}");
    }
    assert!(on.contains(&LINUX_URI_SCHEME_MIME));
    assert!(!off.contains(&LINUX_URI_SCHEME_MIME));
}

#[test]
fn turning_links_off_and_on_edits_only_our_scheme_entries_and_restores_the_default() {
    let config = unique_temp_dir("okp-uri-toggle-default");
    let path = config.path().join("mimeapps.list");
    let original = "# managed by hand\n[Default Applications]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\nvideo/mp4=com.befeast.okplayer.desktop;\ntext/html=firefox.desktop;\n\n[Added Associations]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\nimage/png=eog.desktop;\n";
    fs::write(&path, original).expect("mimeapps.list fixture");
    assert!(uri_scheme_handling_enabled(config.path()));

    let off = set_uri_scheme_handling(config.path(), false, false).expect("turn links off");
    assert_eq!(
        off,
        UriSchemeHandlingChange {
            restore_default_on_enable: true,
            restored_default: false,
        },
        "OK Player was the default, so turning links back on has to restore it"
    );
    assert!(!uri_scheme_handling_enabled(config.path()));
    assert_eq!(
        fs::read_to_string(&path).expect("mimeapps.list"),
        "# managed by hand\n[Default Applications]\nvideo/mp4=com.befeast.okplayer.desktop;\ntext/html=firefox.desktop;\n\n[Added Associations]\nimage/png=eog.desktop;\n\n[Removed Associations]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n"
    );

    let on = set_uri_scheme_handling(config.path(), true, off.restore_default_on_enable)
        .expect("turn links on");
    assert_eq!(
        on,
        UriSchemeHandlingChange {
            restore_default_on_enable: false,
            restored_default: true,
        }
    );
    assert!(uri_scheme_handling_enabled(config.path()));
    let list = mimeapps::read_mimeapps(&path).expect("mimeapps.list");
    assert_eq!(
        list.entries(mimeapps::DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME),
        vec![LINUX_DESKTOP_ID.to_owned()]
    );
    assert!(
        list.entries(mimeapps::REMOVED_ASSOCIATIONS, LINUX_URI_SCHEME_MIME)
            .is_empty()
    );
    let text = list.render();
    for kept in [
        "# managed by hand\n",
        "video/mp4=com.befeast.okplayer.desktop;\n",
        "text/html=firefox.desktop;\n",
        "image/png=eog.desktop;\n",
    ] {
        assert!(text.contains(kept), "{kept:?} lost from:\n{text}");
    }
}

#[test]
fn turning_links_off_leaves_another_apps_default_and_does_not_claim_it_back() {
    let config = unique_temp_dir("okp-uri-toggle-foreign");
    let path = config.path().join("mimeapps.list");
    fs::write(
        &path,
        "[Default Applications]\nx-scheme-handler/ok-player=other.desktop;\n",
    )
    .expect("mimeapps.list fixture");

    let off = set_uri_scheme_handling(config.path(), false, false).expect("turn links off");
    assert!(!off.restore_default_on_enable);
    let on = set_uri_scheme_handling(config.path(), true, false).expect("turn links on");
    assert!(!on.restored_default);
    let list = mimeapps::read_mimeapps(&path).expect("mimeapps.list");
    assert_eq!(
        list.entries(mimeapps::DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME),
        vec!["other.desktop".to_owned()]
    );

    // Make Default while links were off is remembered by the caller and passed back in.
    set_uri_scheme_handling(config.path(), false, false).expect("turn links off");
    let on = set_uri_scheme_handling(config.path(), true, true).expect("turn links on");
    assert!(on.restored_default);
    assert_eq!(
        mimeapps::read_mimeapps(&path)
            .expect("mimeapps.list")
            .entries(mimeapps::DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME),
        vec![LINUX_DESKTOP_ID.to_owned(), "other.desktop".to_owned()]
    );
}

#[test]
fn turning_links_off_without_a_mimeapps_list_creates_one_and_keeps_a_pending_restore() {
    let root = unique_temp_dir("okp-uri-toggle-fresh");
    let config = root.path().join("config");
    assert!(
        uri_scheme_handling_enabled(&config),
        "links are on until the user turns them off"
    );
    let off = set_uri_scheme_handling(&config, false, true).expect("turn links off");
    assert!(
        off.restore_default_on_enable,
        "an earlier Make Default stays pending while links are off"
    );
    assert!(!uri_scheme_handling_enabled(&config));
    assert_eq!(
        fs::read_to_string(config.join("mimeapps.list")).expect("created mimeapps.list"),
        "[Removed Associations]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n"
    );
}

/// What GIO, the lookup Firefox and `gio open` use, says about the scheme under an isolated
/// XDG tree whose only application is an OK Player desktop entry. The first line names the
/// default handler.
fn gio_scheme_report(gio: &Path, root: &Path) -> String {
    let output = Command::new(gio)
        .arg("mime")
        .arg(LINUX_URI_SCHEME_MIME)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("LC_ALL", "C")
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CONFIG_DIRS", root.join("system"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_DATA_DIRS", root.join("system"))
        .output()
        .expect("gio mime should run");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn gio_stops_offering_ok_player_for_links_while_handling_is_off() {
    let Some(gio) = find_executable("gio") else {
        eprintln!("skipped: gio is not installed, so the GIO lookup cannot be exercised");
        return;
    };
    let root = unique_temp_dir("okp-uri-toggle-gio");
    let applications = root.path().join("data/applications");
    fs::create_dir_all(&applications).expect("applications dir");
    fs::create_dir_all(root.path().join("system")).expect("empty system dirs");
    fs::write(
        applications.join(LINUX_DESKTOP_ID),
        "[Desktop Entry]\nType=Application\nName=OK Player\nExec=true %U\nMimeType=video/mp4;x-scheme-handler/ok-player;\n",
    )
    .expect("desktop entry");
    // What the package's update-desktop-database run leaves behind; GIO looks types up here.
    fs::write(
        applications.join("mimeinfo.cache"),
        "[MIME Cache]\nvideo/mp4=com.befeast.okplayer.desktop;\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n",
    )
    .expect("mimeinfo.cache");
    // The state after Make Default.
    let config = root.path().join("config");
    fs::create_dir_all(&config).expect("config dir");
    fs::write(
        config.join("mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n",
    )
    .expect("mimeapps.list");

    let names_ok_player_as_default = |report: &str| {
        report
            .lines()
            .next()
            .unwrap_or_default()
            .ends_with(LINUX_DESKTOP_ID)
    };
    let before = gio_scheme_report(&gio, root.path());
    assert!(
        names_ok_player_as_default(&before),
        "the fixture should make OK Player the default:\n{before}"
    );

    // GIO keeps answering with a [Default Applications] entry even when the association is
    // removed, so turning links off has to drop the default too.
    let off_change = set_uri_scheme_handling(&config, false, false).expect("turn links off");
    let off = gio_scheme_report(&gio, root.path());
    assert!(
        !off.contains(LINUX_DESKTOP_ID),
        "links off must stop offering OK Player:\n{off}"
    );

    set_uri_scheme_handling(&config, true, off_change.restore_default_on_enable)
        .expect("turn links on");
    let on = gio_scheme_report(&gio, root.path());
    assert!(
        names_ok_player_as_default(&on),
        "links on must make OK Player the default again:\n{on}"
    );
}

/// A competing handler for the scheme in [`LinkDesktop`].
const OTHER_LINK_HANDLER: &str = "org.example.otherplayer.desktop";

/// An isolated XDG tree for running the real xdg-utils, GIO and OK Player's own integration code
/// against. It holds an OK Player desktop entry whose `Exec` writes the link it receives to
/// `handler.out`, a competing handler, a `mimeinfo.cache` like the one the package's
/// `update-desktop-database` run leaves behind, an empty config directory, empty system
/// directories, and a settings file of its own.
struct LinkDesktop {
    root: tempfile::TempDir,
}

impl LinkDesktop {
    /// `cached_handlers` is the `mimeinfo.cache` value for the scheme, most preferred first.
    fn new(prefix: &str, cached_handlers: &[&str]) -> Self {
        let root = unique_temp_dir(prefix);
        let applications = root.path().join("data/applications");
        fs::create_dir_all(&applications).expect("applications dir");
        fs::create_dir_all(root.path().join("system")).expect("empty system dirs");
        fs::create_dir_all(root.path().join("config")).expect("config dir");
        let handler = root.path().join("handler.sh");
        fs::write(
            &handler,
            format!(
                "printf '%s\\n' \"$@\" > '{}'\n",
                root.path().join("handler.out").display()
            ),
        )
        .expect("handler script");
        // `/bin/sh` runs the script, so it is never executed directly: exec'ing a file another
        // test thread's fork may still hold open for writing fails with ETXTBSY.
        fs::write(
            applications.join(LINUX_DESKTOP_ID),
            format!(
                "[Desktop Entry]\nType=Application\nName=OK Player\nExec=/bin/sh {} %U\nMimeType={};{LINUX_URI_SCHEME_MIME};\n",
                handler.display(),
                LINUX_KEY_MEDIA_MIME_TYPES.join(";")
            ),
        )
        .expect("OK Player desktop entry");
        fs::write(
            applications.join(OTHER_LINK_HANDLER),
            format!(
                "[Desktop Entry]\nType=Application\nName=Other\nExec=/bin/true %U\nMimeType={LINUX_URI_SCHEME_MIME};\n"
            ),
        )
        .expect("competing desktop entry");
        fs::write(
            applications.join("mimeinfo.cache"),
            format!(
                "[MIME Cache]\n{LINUX_URI_SCHEME_MIME}={};\n",
                cached_handlers.join(";")
            ),
        )
        .expect("mimeinfo.cache");
        Self { root }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn config(&self) -> PathBuf {
        self.path().join("config")
    }

    fn mimeapps(&self) -> mimeapps::MimeAppsList {
        mimeapps::read_mimeapps(&mimeapps::user_mimeapps_path(&self.config()))
            .expect("mimeapps.list")
    }

    fn settings_path(&self) -> PathBuf {
        self.path().join("settings/settings.json")
    }

    /// The settings as OK Player reads them at startup.
    fn settings(&self) -> settings::SettingsStore {
        settings::SettingsStore::open_at(self.settings_path())
    }

    fn desktop_entry(&self) -> String {
        fs::read_to_string(self.path().join("data/applications").join(LINUX_DESKTOP_ID))
            .expect("OK Player desktop entry")
    }

    /// The whole environment a tool gets: this tree and `XDG_CURRENT_DESKTOP=desktop`.
    fn environment(&self, desktop: &str) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let root = self.path();
        [
            ("PATH", env::var_os("PATH").unwrap_or_default()),
            ("HOME", root.into()),
            ("LC_ALL", "C".into()),
            ("XDG_CONFIG_HOME", root.join("config").into()),
            ("XDG_CONFIG_DIRS", root.join("system").into()),
            ("XDG_DATA_HOME", root.join("data").into()),
            ("XDG_DATA_DIRS", root.join("system").into()),
            ("XDG_CURRENT_DESKTOP", desktop.into()),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value))
        .collect()
    }

    fn xdg_mime(&self, program: &Path, desktop: &str) -> XdgMime {
        XdgMime::with_environment(program.to_path_buf(), self.environment(desktop))
    }

    /// What OK Player reports for this tree, through the real xdg-mime on `desktop`.
    fn state(&self, xdg_mime: &XdgMime) -> UriSchemeState {
        UriSchemeState::read(
            Some(&self.desktop_entry()),
            Some(&self.config()),
            Some(xdg_mime),
        )
    }

    /// Open `link` with the real `xdg-open` on `desktop`, the way a browser hands it over, and
    /// report whether xdg-open succeeded. `BROWSER=false` keeps every browser fallback from
    /// running; the display variable only satisfies xdg-open's display check.
    fn xdg_open(&self, program: &Path, desktop: &str, link: &str) -> bool {
        let mut command = Command::new(program);
        command
            .arg(link)
            .env_clear()
            .envs(self.environment(desktop))
            .env("WAYLAND_DISPLAY", "okp-test-no-display")
            .env("BROWSER", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("xdg-open should start");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = child.try_wait().expect("xdg-open should be waitable") {
                return status.success();
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("xdg-open did not finish within 30 s");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The link OK Player's desktop entry was started with, waiting up to `patience` for a
    /// launcher that does not wait for its child (GIO).
    fn handler_received(&self, patience: Duration) -> Option<String> {
        let out = self.path().join("handler.out");
        let deadline = Instant::now() + patience;
        loop {
            if let Ok(text) = fs::read_to_string(&out)
                && !text.is_empty()
            {
                fs::remove_file(&out).expect("handler.out should be removable");
                return Some(text.trim_end().to_owned());
            }
            if Instant::now() > deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A Make Default that records the MIME types it was asked to claim instead of running xdg-mime.
fn recorded_make_default(
    config: Option<&Path>,
    settings: &mut settings::SettingsStore,
) -> (MakeDefaultOutcome, Vec<String>) {
    let mut claimed = Vec::new();
    let outcome = apply_make_default(config, settings, |mime| {
        claimed.push(mime.to_owned());
        Ok(())
    })
    .expect("Make Default should succeed");
    (outcome, claimed)
}

#[test]
fn portable_make_default_registers_and_launches_the_appimage() {
    let (Some(xdg_mime), Some(gio)) = (find_executable("xdg-mime"), find_executable("gio")) else {
        eprintln!("skipped: xdg-mime and GIO are required");
        return;
    };
    let desktop = LinkDesktop::new("okp-portable-default", &[OTHER_LINK_HANDLER]);
    let data = desktop.path().join("data");
    let applications = data.join("applications");
    let entry = applications.join(LINUX_DESKTOP_ID);
    fs::remove_file(&entry).unwrap();
    fs::write(
        applications.join(OTHER_LINK_HANDLER),
        "[Desktop Entry]\nType=Application\nName=Other\nExec=/bin/true %U\nMimeType=video/mp4;\n",
    )
    .unwrap();
    fs::write(
        mimeapps::user_mimeapps_path(&desktop.config()),
        format!("[Default Applications]\nvideo/mp4={OTHER_LINK_HANDLER};\n"),
    )
    .unwrap();
    let xdg = desktop.xdg_mime(&xdg_mime, "GNOME");
    assert_eq!(
        xdg.query_default("video/mp4").as_deref(),
        Some(OTHER_LINK_HANDLER)
    );

    let appimage = desktop.path().join(r#"OK Player "$%\`.AppImage"#);
    let output = desktop.path().join("media.out");
    okp_test_fixtures::write_executable(
        &appimage,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$APPIMAGE_EXTRACT_AND_RUN\" \"$@\" > '{}'\n",
            output.display()
        ),
    );
    ensure_media_desktop_entry(Some(&data), None, || {
        media_desktop_launcher(Some(appimage.clone()), true, || {
            panic!("use the outer AppImage")
        })
    })
    .expect("register portable desktop entry");
    assert!(entry.is_file());

    let config = desktop.config();
    let mut settings = desktop.settings();
    apply_link_toggle(&config, &mut settings, false).unwrap();
    let outcome = apply_make_default(Some(&config), &mut settings, |mime| {
        xdg.claim_for_ok_player(mime)
    })
    .expect("claim media defaults");
    assert_eq!(outcome.uri_scheme, UriSchemeClaim::Deferred);
    assert_eq!(
        count_default_key_media_mimes(&xdg),
        LINUX_KEY_MEDIA_MIME_TYPES.len()
    );
    assert!(!xdg.names_ok_player(LINUX_URI_SCHEME_MIME));

    // Use the distro's read-only MIME type database without exposing its application entries.
    std::os::unix::fs::symlink("/usr/share/mime", desktop.path().join("system/mime")).unwrap();
    let media = desktop.path().join("sample video.mp4");
    fs::write(&media, b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom").unwrap();
    let open = Command::new(&gio)
        .args(["open", media.to_str().unwrap()])
        .env_clear()
        .envs(desktop.environment("GNOME"))
        .output()
        .unwrap();
    assert!(
        open.status.success(),
        "{}",
        String::from_utf8_lossy(&open.stderr)
    );
    assert_eq!(
        fs::read_to_string(output).unwrap().trim_end(),
        format!("1\n{}", media.display())
    );

    xdg.set_default(OTHER_LINK_HANDLER, "video/mp4").unwrap();
    assert_eq!(
        xdg.query_default("video/mp4").as_deref(),
        Some(OTHER_LINK_HANDLER)
    );
}

#[test]
fn portable_default_survives_xdg_mime_executable_lookup_without_extract_mode() {
    let Some(xdg_mime) = find_executable("xdg-mime") else {
        eprintln!("skipped: xdg-mime is required");
        return;
    };
    let desktop = LinkDesktop::new("okp-default-launcher", &[OTHER_LINK_HANDLER]);
    let data = desktop.path().join("data");
    let entry = data.join("applications").join(LINUX_DESKTOP_ID);
    fs::remove_file(&entry).unwrap();
    // Without a system default the MIME fallback can choose our entry even
    // when xdg-mime discards the user's explicit choice as non-executable.
    fs::write(
        desktop.path().join("system/mimeapps.list"),
        format!("[Default Applications]\nvideo/mp4={OTHER_LINK_HANDLER};\n"),
    )
    .unwrap();
    let xdg = desktop.xdg_mime(&xdg_mime, "GNOME");
    for file in ["Player.AppImage", "Player copy.AppImage"] {
        let launcher = desktop.path().join(file);
        std::os::unix::fs::symlink("/bin/true", &launcher).unwrap();
        let existing = entry.is_file().then_some(entry.as_path());
        ensure_media_desktop_entry(Some(&data), existing, || {
            media_desktop_launcher(Some(launcher), false, || panic!("use the AppImage"))
        })
        .unwrap();
        xdg.set_default(OTHER_LINK_HANDLER, "video/mp4").unwrap();
        assert_eq!(
            xdg.query_default("video/mp4").as_deref(),
            Some(OTHER_LINK_HANDLER)
        );
        xdg.claim_for_ok_player("video/mp4")
            .expect("xdg-mime must recognise the portable launcher's executable");
    }
}

#[test]
fn portable_desktop_entry_repoints_after_move_and_preserves_installer_entries() {
    let root = unique_temp_dir("okp-portable-move");
    let data = root.path();
    let entry = data.join("applications").join(LINUX_DESKTOP_ID);
    let launcher = |name| {
        let path = data.join(name);
        std::os::unix::fs::symlink("/bin/true", &path).unwrap();
        path
    };
    let original = launcher("original.AppImage");
    let moved = launcher("moved.AppImage");
    ensure_media_desktop_entry(Some(data), None, || {
        media_desktop_launcher(None, false, || Ok(original.clone()))
    })
    .unwrap();
    assert!(
        fs::read_to_string(&entry)
            .unwrap()
            .contains("original.AppImage")
    );

    ensure_media_desktop_entry(Some(data), Some(&entry), || {
        media_desktop_launcher(Some(moved), false, || panic!("use the outer AppImage"))
    })
    .unwrap();
    let updated = fs::read_to_string(&entry).unwrap();
    assert!(updated.contains("moved.AppImage"));
    assert!(!updated.contains("original.AppImage"));

    let error = ensure_media_desktop_entry(Some(data), Some(&entry), || {
        media_desktop_launcher(Some(data.join("missing.AppImage")), false, || {
            panic!("broken AppImage")
        })
    })
    .unwrap_err();
    assert!(error.contains("Reopen OK Player"));
    assert_eq!(fs::read_to_string(&entry).unwrap(), updated);

    let installed = "[Desktop Entry]\nType=Application\nName=OK Player\nExec=ok-player %U\n";
    fs::write(&entry, installed).unwrap();
    ensure_media_desktop_entry(Some(data), Some(&entry), || panic!("reuse installed entry"))
        .unwrap();
    assert_eq!(fs::read_to_string(&entry).unwrap(), installed);
}

#[test]
fn make_default_claims_links_while_on_and_keeps_the_claim_for_later_while_off() {
    let desktop = LinkDesktop::new("okp-uri-make-default", &[OTHER_LINK_HANDLER]);
    let config = desktop.config();

    let mut settings = desktop.settings();
    let (outcome, claimed) = recorded_make_default(Some(&config), &mut settings);
    assert_eq!(outcome.uri_scheme, UriSchemeClaim::Claimed);
    assert!(claimed.iter().any(|mime| mime == LINUX_URI_SCHEME_MIME));
    for mime in LINUX_KEY_MEDIA_MIME_TYPES {
        assert!(claimed.iter().any(|claimed| claimed == mime), "{mime}");
    }
    assert!(!settings.restore_uri_scheme_default());
    assert!(
        outcome.status().contains("ok-player:// links."),
        "{}",
        outcome.status()
    );

    apply_link_toggle(&config, &mut settings, false).expect("turn links off");
    let (outcome, claimed) = recorded_make_default(Some(&config), &mut settings);
    assert_eq!(outcome.uri_scheme, UriSchemeClaim::Deferred);
    assert!(outcome.settings_saved);
    assert!(
        !claimed.iter().any(|mime| mime == LINUX_URI_SCHEME_MIME),
        "Make Default must not claim the scheme while links are off: {claimed:?}"
    );
    assert_eq!(claimed.len(), LINUX_KEY_MEDIA_MIME_TYPES.len());
    assert!(
        outcome.status().contains("when you turn them on"),
        "{}",
        outcome.status()
    );

    // The claim survives a restart and is honoured when links are turned back on.
    let mut restarted = desktop.settings();
    assert!(restarted.restore_uri_scheme_default());
    let on = apply_link_toggle(&config, &mut restarted, true).expect("turn links on");
    assert!(on.change.restored_default);
    assert_eq!(
        desktop
            .mimeapps()
            .entries(mimeapps::DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME),
        vec![LINUX_DESKTOP_ID.to_owned()]
    );
    assert!(!desktop.settings().restore_uri_scheme_default());
}

#[test]
fn make_default_reports_failed_types_and_keeps_no_pending_claim() {
    let desktop = LinkDesktop::new("okp-uri-make-default-fail", &[OTHER_LINK_HANDLER]);
    let config = desktop.config();
    let mut settings = desktop.settings();
    apply_link_toggle(&config, &mut settings, false).expect("turn links off");

    let error = apply_make_default(Some(&config), &mut settings, |mime| {
        if mime == "video/mp4" {
            Err(format!("{mime} (exit status: 4)"))
        } else {
            Ok(())
        }
    })
    .expect_err("a failed type fails Make Default");
    assert_eq!(error, "video/mp4 (exit status: 4)");
    assert!(!settings.restore_uri_scheme_default());
}

#[test]
fn the_pending_default_restore_survives_a_restart() {
    let desktop = LinkDesktop::new("okp-uri-restore-restart", &[LINUX_DESKTOP_ID]);
    let config = desktop.config();
    fs::write(
        mimeapps::user_mimeapps_path(&config),
        "[Default Applications]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n",
    )
    .expect("mimeapps.list after Make Default");

    let off = apply_link_toggle(&config, &mut desktop.settings(), false).expect("turn links off");
    assert!(off.change.restore_default_on_enable);
    assert!(off.settings_saved);

    let mut restarted = desktop.settings();
    assert!(
        restarted.restore_uri_scheme_default(),
        "turning links off while OK Player was their default must be remembered on disk"
    );
    let on = apply_link_toggle(&config, &mut restarted, true).expect("turn links on");
    assert!(on.change.restored_default);
    assert_eq!(
        desktop
            .mimeapps()
            .entries(mimeapps::DEFAULT_APPLICATIONS, LINUX_URI_SCHEME_MIME),
        vec![LINUX_DESKTOP_ID.to_owned()]
    );
    assert!(!desktop.settings().restore_uri_scheme_default());
}

#[test]
fn link_switch_status_never_says_links_are_gone_while_xdg_mime_still_reaches_ok_player() {
    let off = UriSchemeHandlingChange {
        restore_default_on_enable: true,
        restored_default: false,
    };
    let reachable = link_toggle_status(false, off, uri_scheme_state(true, false, Some(true)));
    assert!(
        reachable.contains("xdg-mime still names OK Player") && reachable.contains("xdg-open"),
        "{reachable}"
    );
    assert!(
        !reachable.contains("removed as their handler"),
        "{reachable}"
    );
    for default in [None, Some(false)] {
        let gone = link_toggle_status(false, off, uri_scheme_state(true, false, default));
        assert!(gone.contains("removed as their handler"), "{gone}");
    }
    let restored = UriSchemeHandlingChange {
        restore_default_on_enable: false,
        restored_default: true,
    };
    assert!(
        link_toggle_status(true, restored, uri_scheme_state(true, true, Some(true)))
            .contains("default again")
    );
}

#[test]
fn make_default_makes_xdg_mime_name_ok_player_for_links() {
    let Some(xdg_mime) = find_executable("xdg-mime") else {
        eprintln!("skipped: xdg-mime is not installed");
        return;
    };
    let desktop = LinkDesktop::new(
        "okp-uri-make-default-xdg",
        &[OTHER_LINK_HANDLER, LINUX_DESKTOP_ID],
    );
    let xdg = desktop.xdg_mime(&xdg_mime, "Hyprland");
    assert_eq!(
        xdg.query_default(LINUX_URI_SCHEME_MIME).as_deref(),
        Some(OTHER_LINK_HANDLER),
        "the fixture starts with another application as the default"
    );

    let outcome = apply_make_default(Some(&desktop.config()), &mut desktop.settings(), |mime| {
        xdg.set_default(LINUX_DESKTOP_ID, mime)
    })
    .expect("Make Default with the real xdg-mime");
    assert_eq!(outcome.uri_scheme, UriSchemeClaim::Claimed);

    // Acceptance criterion 1 of #850, through the real tool.
    assert_eq!(
        xdg.query_default(LINUX_URI_SCHEME_MIME).as_deref(),
        Some(LINUX_DESKTOP_ID)
    );
    assert_eq!(
        count_default_key_media_mimes(&xdg),
        LINUX_KEY_MEDIA_MIME_TYPES.len()
    );
    assert_eq!(
        desktop.state(&xdg).diagnostics(),
        "v1, handling on; registered (default)"
    );
    if let Some(gio) = find_executable("gio") {
        let report = gio_scheme_report(&gio, desktop.path());
        assert!(
            report
                .lines()
                .next()
                .unwrap_or_default()
                .ends_with(LINUX_DESKTOP_ID),
            "GIO should agree:\n{report}"
        );
    }
}

#[test]
fn make_default_while_links_are_off_leaves_them_off_until_they_are_turned_on() {
    let Some(xdg_mime) = find_executable("xdg-mime") else {
        eprintln!("skipped: xdg-mime is not installed");
        return;
    };
    let desktop = LinkDesktop::new(
        "okp-uri-make-default-off-xdg",
        &[OTHER_LINK_HANDLER, LINUX_DESKTOP_ID],
    );
    let config = desktop.config();
    let xdg = desktop.xdg_mime(&xdg_mime, "Hyprland");
    let mut settings = desktop.settings();
    apply_link_toggle(&config, &mut settings, false).expect("turn links off");

    let outcome = apply_make_default(Some(&config), &mut settings, |mime| {
        xdg.set_default(LINUX_DESKTOP_ID, mime)
    })
    .expect("Make Default with the real xdg-mime");
    assert_eq!(outcome.uri_scheme, UriSchemeClaim::Deferred);
    assert_eq!(
        xdg.query_default(LINUX_URI_SCHEME_MIME).as_deref(),
        Some(OTHER_LINK_HANDLER),
        "Make Default must not claim links while they are off"
    );
    assert!(
        !desktop.mimeapps().contains(
            mimeapps::DEFAULT_APPLICATIONS,
            LINUX_URI_SCHEME_MIME,
            LINUX_DESKTOP_ID
        ),
        "a default beside the removed association would turn links back on for GIO"
    );
    assert_eq!(
        count_default_key_media_mimes(&xdg),
        LINUX_KEY_MEDIA_MIME_TYPES.len()
    );
    if let Some(gio) = find_executable("gio") {
        let report = gio_scheme_report(&gio, desktop.path());
        assert!(
            !report.contains(LINUX_DESKTOP_ID),
            "links stay off for GIO:\n{report}"
        );
    }

    let on = apply_link_toggle(&config, &mut desktop.settings(), true).expect("turn links on");
    assert!(on.change.restored_default);
    assert_eq!(
        xdg.query_default(LINUX_URI_SCHEME_MIME).as_deref(),
        Some(LINUX_DESKTOP_ID)
    );
    if let Some(gio) = find_executable("gio") {
        let report = gio_scheme_report(&gio, desktop.path());
        assert!(
            report
                .lines()
                .next()
                .unwrap_or_default()
                .ends_with(LINUX_DESKTOP_ID),
            "GIO should name OK Player once links are on:\n{report}"
        );
    }
}

#[test]
fn links_off_still_reach_ok_player_where_xdg_open_falls_back_to_xdg_mime_and_the_report_says_so() {
    let (Some(xdg_mime), Some(xdg_open)) =
        (find_executable("xdg-mime"), find_executable("xdg-open"))
    else {
        eprintln!("skipped: xdg-utils is not installed");
        return;
    };
    let gio = find_executable("gio");
    let link = "ok-player://open?url=http%3A%2F%2Fexample.org%2Fa.mp4";
    let desktop = LinkDesktop::new("okp-uri-xdg-open", &[LINUX_DESKTOP_ID]);
    let config = desktop.config();
    fs::write(
        mimeapps::user_mimeapps_path(&config),
        "[Default Applications]\nx-scheme-handler/ok-player=com.befeast.okplayer.desktop;\n",
    )
    .expect("mimeapps.list after Make Default");
    // Hyprland is a session xdg-open does not recognise, so it uses its xdg-mime lookup.
    let xdg = desktop.xdg_mime(&xdg_mime, "Hyprland");

    if gio.is_some() {
        // On GNOME xdg-open calls `gio open`; with links on it reaches the player.
        assert!(desktop.xdg_open(&xdg_open, "GNOME", link));
        assert_eq!(
            desktop.handler_received(Duration::from_secs(10)).as_deref(),
            Some(link)
        );
    }

    let off = apply_link_toggle(&config, &mut desktop.settings(), false).expect("turn links off");

    // xdg-mime ignores [Removed Associations] and falls back to mimeinfo.cache, so xdg-open
    // still hands the link to OK Player on such a session.
    assert!(desktop.xdg_open(&xdg_open, "Hyprland", link));
    assert_eq!(
        desktop.handler_received(Duration::ZERO).as_deref(),
        Some(link)
    );
    // GIO honours the removal: on GNOME the link no longer reaches the player.
    if gio.is_some() {
        assert!(!desktop.xdg_open(&xdg_open, "GNOME", link));
        assert_eq!(desktop.handler_received(Duration::ZERO), None);
    }

    // So the report must not call the links gone.
    let state = desktop.state(&xdg);
    assert_eq!(
        state.diagnostics(),
        "v1, handling off; still reachable via xdg-mime"
    );
    assert!(matches!(state.row_content(), ("Partly off", _, _)));
    let status = link_toggle_status(false, off.change, state);
    assert!(status.contains("xdg-open"), "{status}");

    apply_link_toggle(&config, &mut desktop.settings(), true).expect("turn links on");
    assert_eq!(
        desktop.state(&xdg).diagnostics(),
        "v1, handling on; registered (default)"
    );
}

#[test]
fn command_lines_with_a_link_become_link_launches_and_others_parse_as_before() {
    fn launch(args: &[&str]) -> CommandLineLaunch {
        command_line_launch(
            args.iter().map(Into::into).collect(),
            Some(Path::new("/cwd")),
            Some("startup-1".to_owned()),
        )
    }
    let link_parts = |launch: CommandLineLaunch| match launch {
        CommandLineLaunch::Link(link) => link,
        CommandLineLaunch::Args(_) => panic!("a command line with a link is a link launch"),
    };

    let link = link_parts(launch(&["ok-player://open?path=%2Fmedia%2Fa.mkv&t=5"]));
    let parsed = link.parsed.as_ref().expect("a well-formed link parses");
    assert_eq!(parsed.action, ok_player_uri::Action::Open);
    assert_eq!(
        parsed.target,
        ok_player_uri::ParsedTarget::Path(b"/media/a.mkv".to_vec())
    );
    assert_eq!(parsed.start, Some(5.0));
    assert_eq!(link.startup_id.as_deref(), Some("startup-1"));

    // A link with anything else rejects the whole launch: no file opens, no switch counts.
    for args in [
        &["ok-player://open?path=%2Fmedia%2Fa.mkv", "/media/b.mkv"][..],
        &["--resume", "10", "ok-player://open?path=%2Fmedia%2Fa.mkv"],
    ] {
        let link = link_parts(launch(args));
        assert_eq!(
            link.parsed.as_ref().err(),
            Some(&(None, ok_player_uri::Reason::LaunchShape)),
            "{args:?}"
        );
    }
    // An action v1 does not have rejects with the core's fixed reason, not the action text.
    let link = link_parts(launch(&["ok-player://pause"]));
    assert_eq!(
        link.parsed.as_ref().err(),
        Some(&(None, ok_player_uri::Reason::UnsupportedAction))
    );
    let link = link_parts(launch(&["ok-player://add?url=%G1"]));
    assert_eq!(
        link.parsed.as_ref().err(),
        Some(&(
            Some(ok_player_uri::Action::Add),
            ok_player_uri::Reason::BadPercentEncoding
        ))
    );

    // Ordinary media keeps its path through the old parser, relative paths and all.
    let CommandLineLaunch::Args(args) = launch(&["https://example.test/a.mp4", "clip.mkv"]) else {
        panic!("a command line without a link parses as before");
    };
    assert_eq!(
        args.items,
        vec![
            url_item("https://example.test/a.mp4"),
            local_item("/cwd/clip.mkv"),
        ]
    );
}

#[test]
fn a_launching_process_hands_over_its_startup_id_in_the_platform_data() {
    let data = |entries: &[(&str, &str)]| {
        let dict = glib::VariantDict::new(None);
        for (key, value) in entries {
            dict.insert(key, *value);
        }
        dict.end()
    };
    assert_eq!(
        startup_id_from_platform_data(Some(&data(&[("activation-token", "wayland-token")]))),
        Some("wayland-token".to_owned())
    );
    assert_eq!(
        startup_id_from_platform_data(Some(&data(&[("desktop-startup-id", "x11-id")]))),
        Some("x11-id".to_owned())
    );
    assert_eq!(
        startup_id_from_platform_data(Some(&data(&[
            ("desktop-startup-id", "x11-id"),
            ("activation-token", "wayland-token"),
        ]))),
        Some("wayland-token".to_owned())
    );
    assert_eq!(
        startup_id_from_platform_data(Some(&data(&[("activation-token", "")]))),
        None
    );
    assert_eq!(startup_id_from_platform_data(Some(&data(&[]))), None);
    assert_eq!(startup_id_from_platform_data(None), None);
}

#[test]
fn the_shell_keeps_its_own_yt_dlp_under_the_data_home() {
    use okp_core::managed_tools::{ManagedToolsSetting, Packaging, ToolSpec};
    use std::os::unix::fs::PermissionsExt;

    // The Open URL smoke exercises window startup with a fresh data home.
    let Some(spec) = ToolSpec::yt_dlp() else {
        return;
    };
    let root = unique_temp_dir("okp-gtk-managed-tools");
    let release = root.path().join("release");
    fs::create_dir_all(&release).unwrap();
    let script = b"#!/bin/sh\necho 2026.12.15\n";
    // Packed as this platform's release ships it: on Linux the unpacked
    // ("onedir") build in a zip (#1250).
    let asset = match spec.packaging {
        Packaging::ZipDir { entry } => {
            use std::io::Write;
            let mut buffer = std::io::Cursor::new(Vec::new());
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file(
                    entry,
                    zip::write::SimpleFileOptions::default().unix_permissions(0o755),
                )
                .unwrap();
            writer.write_all(script).unwrap();
            writer.finish().unwrap();
            buffer.into_inner()
        }
        _ => script.to_vec(),
    };
    fs::write(
        release.join("SHA2-256SUMS"),
        format!(
            "{}  {}\n",
            okp_core::sha256sums::sha256_hex(&asset),
            spec.asset
        ),
    )
    .unwrap();
    fs::write(release.join(spec.asset), &asset).unwrap();

    // Off: discovery stays on PATH, nothing is installed (the negative control).
    let off_home = root.path().join("off");
    let mut off = ShellUrlResolver::default();
    off.enable_managed_tools_with(&ManagedToolsSetting::Off, Some(off_home.clone()));
    assert!(off.managed_executable().is_none());
    assert!(!off.installing_managed_tools());
    assert!(!off_home.exists());

    let data_home = root.path().join("data");
    let mut resolver = ShellUrlResolver::default();
    resolver.enable_managed_tools_with(
        &ManagedToolsSetting::Directory(release),
        Some(data_home.clone()),
    );
    let expected = match spec.packaging {
        Packaging::ZipDir { entry } => data_home.join("ok-player/tools/yt-dlp/current").join(entry),
        _ => data_home.join("ok-player/tools/yt-dlp/yt-dlp"),
    };
    assert_eq!(resolver.managed_executable(), Some(expected.as_path()));
    resolver.wait_for_managed_update();
    assert_eq!(resolver.discover(), Some(expected.clone()));
    let mode = fs::metadata(&expected).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let open_url = resolver.open_url_state();
    assert!(open_url.yt_dlp_available);
    assert_eq!(
        open_url.yt_dlp_hint,
        youtube_open::youtube_support_hint(true)
    );
}

#[test]
fn youtube_resolver_probe_mirrors_a_path_lookup() {
    // The Open URL surface gates page URLs on the session resolver's probe, so on Linux it must
    // agree with a direct PATH lookup for the named resolver and never panic when it is absent.
    let found = find_executable(youtube_open::YOUTUBE_RESOLVER).is_some();
    let open_url = ShellUrlResolver::default().open_url_state();
    assert_eq!(open_url.yt_dlp_available, found);
    assert_eq!(
        open_url.yt_dlp_hint,
        youtube_open::youtube_support_hint(found)
    );
}

#[test]
fn find_executable_rejects_a_file_without_an_execute_bit() {
    use std::os::unix::fs::PermissionsExt;

    // A resolver that sits on PATH but is not runnable must not count as "found": mpv's ytdl
    // hook would spawn it and fail with a generic exec error instead of showing the deliberate
    // missing-tooling state. `find_executable` is named for a runnable program, so it gates on
    // the execute bit.
    let dir = unique_temp_dir("okp-find-executable");
    let tool = dir.path().join("yt-dlp");
    fs::write(&tool, b"#!/bin/sh\n").expect("fixture tool should be written");

    let tool_path = tool.to_str().expect("temp path should be valid UTF-8");

    // Mode 0o644: readable data, no execute bit -> not an executable.
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o644))
        .expect("non-executable mode should apply");
    assert_eq!(find_executable(tool_path), None);

    // Add the owner execute bit and the same file now resolves.
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))
        .expect("executable mode should apply");
    assert_eq!(find_executable(tool_path).as_deref(), Some(tool.as_path()));
}

#[test]
fn open_url_classifies_youtube_and_direct_stream_urls() {
    use youtube_open::OpenUrlOutcome;

    // (`route_open_url_text` sends an ok-player: link to the link dispatcher before any of
    // this; the link dispatcher tests drive that.) A real YouTube link, with no resolver on
    // the host, lands in the deliberate missing-tooling state rather than a silent hand-off
    // to libmpv...
    assert_eq!(
        youtube_open::resolve_open_url("https://youtu.be/abc123", false),
        OpenUrlOutcome::YouTubeToolingMissing
    );
    // ...and with the resolver present it plays via mpv's ytdl hook.
    assert_eq!(
        youtube_open::resolve_open_url("https://youtu.be/abc123", true),
        OpenUrlOutcome::PlayYouTube
    );

    // An arbitrary non-YouTube stream URL keeps the existing direct-to-engine outcome
    // regardless of the resolver probe (existing http(s):// playback stays intact).
    for available in [true, false] {
        assert_eq!(
            youtube_open::resolve_open_url("https://example.test/a.mp4", available),
            OpenUrlOutcome::PlayDirect
        );
    }
}

#[test]
fn launch_args_never_queue_a_link_as_media() {
    // `command_line_launch` keeps links away from this parser; should one reach it anyway, it
    // is dropped rather than handed to the engine as a stream URL.
    let mut args: Vec<std::ffi::OsString> = [
        "ok-player://play?id=42",
        "https://example.test/a.mp4",
        "/media/b.mkv",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    {
        use std::os::unix::ffi::OsStringExt;
        args.push(std::ffi::OsString::from_vec(
            b"ok-player://open/media/\xff.mkv".to_vec(),
        ));
    }
    let launch = parse_launch_args_from(args.into_iter());

    assert_eq!(
        launch.items,
        vec![
            url_item("https://example.test/a.mp4"),
            local_item("/media/b.mkv"),
        ]
    );
    assert!(launch.playlists.is_empty() && launch.subtitles.is_empty());
}

#[test]
fn timeline_marks_include_ab_loop_points() {
    let chapters = vec![
        Chapter {
            index: 0,
            time: 0.0,
            title: Some("Start".to_owned()),
        },
        Chapter {
            index: 1,
            time: 42.0,
            title: Some("Scene".to_owned()),
        },
        Chapter {
            index: 2,
            time: f64::NAN,
            title: None,
        },
    ];

    assert_eq!(
        timeline_marks(
            &chapter_times(&chapters),
            &[],
            &[],
            AbLoopState {
                a: Some(0.0),
                b: Some(120.0),
            },
            300.0,
        ),
        vec![
            TimelineMark {
                time: 42.0,
                kind: TimelineMarkKind::Chapter,
            },
            TimelineMark {
                time: 0.0,
                kind: TimelineMarkKind::AbStart,
            },
            TimelineMark {
                time: 120.0,
                kind: TimelineMarkKind::AbEnd,
            },
        ]
    );
}

#[test]
fn timeline_marks_include_bookmarks_and_drop_edge_and_nonfinite() {
    // Bookmarks tick alongside chapters; a mark at 0.0 (the very left edge) and a
    // non-finite time are dropped, exactly like the chapter filter.
    assert_eq!(
        timeline_marks(
            &[],
            &[],
            &[0.0, 90.0, f64::NAN],
            AbLoopState::default(),
            300.0,
        ),
        vec![TimelineMark {
            time: 90.0,
            kind: TimelineMarkKind::Bookmark,
        }]
    );
}

#[test]
fn timeline_marks_drop_chapters_and_bookmarks_at_or_past_duration() {
    // Chapters and bookmarks must map inside the seek scale's [0, duration] range: a
    // mark at exactly the end collapses onto the right handle and one past it would
    // draw off the bar, so both are dropped. A mark comfortably inside survives.
    let chapters = vec![
        Chapter {
            index: 0,
            time: 30.0,
            title: Some("Inside".to_owned()),
        },
        Chapter {
            index: 1,
            time: 120.0,
            title: Some("At the end".to_owned()),
        },
        Chapter {
            index: 2,
            time: 150.0,
            title: Some("Past the end".to_owned()),
        },
    ];

    assert_eq!(
        timeline_marks(
            &chapter_times(&chapters),
            &[],
            &[90.0, 120.0, 200.0],
            AbLoopState::default(),
            120.0
        ),
        vec![
            TimelineMark {
                time: 30.0,
                kind: TimelineMarkKind::Chapter,
            },
            TimelineMark {
                time: 90.0,
                kind: TimelineMarkKind::Bookmark,
            },
        ]
    );
}

#[test]
fn timeline_marks_keep_all_when_duration_unknown() {
    // Before the duration is observed (0.0) there is no upper bound to map against, so
    // every finite, positive mark is kept until the real length arrives.
    let chapters = vec![Chapter {
        index: 0,
        time: 500.0,
        title: None,
    }];

    assert_eq!(
        timeline_marks(
            &chapter_times(&chapters),
            &[],
            &[900.0],
            AbLoopState::default(),
            0.0
        ),
        vec![
            TimelineMark {
                time: 500.0,
                kind: TimelineMarkKind::Chapter,
            },
            TimelineMark {
                time: 900.0,
                kind: TimelineMarkKind::Bookmark,
            },
        ]
    );
}

#[test]
fn timeline_marks_combine_degenerate_ab_loop_points() {
    assert_eq!(
        timeline_marks(
            &[],
            &[],
            &[],
            AbLoopState {
                a: Some(12.0),
                b: Some(12.25),
            },
            300.0,
        ),
        vec![TimelineMark {
            time: 12.125,
            kind: TimelineMarkKind::AbLoop,
        }]
    );
}

#[test]
fn timeline_marks_keep_interval_ticks_distinct_and_in_range() {
    assert_eq!(
        timeline_marks(
            &[],
            &[0.0, 300.0, 600.0, 900.0],
            &[150.0],
            AbLoopState::default(),
            900.0,
        ),
        vec![
            TimelineMark {
                time: 300.0,
                kind: TimelineMarkKind::Interval,
            },
            TimelineMark {
                time: 600.0,
                kind: TimelineMarkKind::Interval,
            },
            TimelineMark {
                time: 150.0,
                kind: TimelineMarkKind::Bookmark,
            },
        ]
    );
}

fn chapter_times(chapters: &[Chapter]) -> Vec<f64> {
    chapters.iter().map(|chapter| chapter.time).collect()
}

fn live_view(
    position: Option<f64>,
    duration: Option<f64>,
    chapters: &[Chapter],
    detection: chapter_math::ChapterDetection,
) -> ChaptersView {
    project_chapters_view(
        Some(SourceKind::Local),
        position,
        duration,
        chapters,
        &[],
        false,
        detection,
    )
}

#[test]
fn snapshot_interval_fallback_never_mixes_with_embedded_chapters() {
    let fallback = SidePanelSnapshot {
        duration: Some(3600.0),
        chapters_view: live_view(
            None,
            Some(3600.0),
            &[],
            chapter_math::ChapterDetection::Idle,
        ),
        ..Default::default()
    };
    assert!(snapshot_has_chapter_surface(&fallback));
    assert_eq!(fallback.chapters_view.markers.len(), 12);

    let chapters = vec![Chapter {
        index: 0,
        time: 0.0,
        title: Some("Intro".to_owned()),
    }];
    let embedded = SidePanelSnapshot {
        chapters_view: live_view(
            None,
            Some(3600.0),
            &chapters,
            chapter_math::ChapterDetection::Idle,
        ),
        chapters,
        duration: Some(3600.0),
        ..Default::default()
    };
    assert!(snapshot_has_chapter_surface(&embedded));
    assert!(embedded.chapters_view.markers.is_empty());

    let unknown_duration = SidePanelSnapshot {
        chapters_view: live_view(None, None, &[], chapter_math::ChapterDetection::Idle),
        ..Default::default()
    };
    assert!(!snapshot_has_chapter_surface(&unknown_duration));
    assert!(unknown_duration.chapters_view.markers.is_empty());
}

/// The panel's copy comes from okp-session, which follows this shell: the empty state, the
/// Detect chapters row, and its honest no-engine outcome.
#[test]
fn chapters_panel_projects_the_linux_reference_copy_from_the_session() {
    let short = live_view(
        Some(1.0),
        Some(8.0),
        &[],
        chapter_math::ChapterDetection::Idle,
    );
    assert_eq!(
        short.empty_message.as_deref(),
        Some("No chapters in this media yet.")
    );
    let detect = short.detection.expect("chapterless media offers detection");
    assert_eq!(
        (
            detect.heading.as_str(),
            detect.title.as_str(),
            detect.subtitle.as_deref()
        ),
        (
            "SCENE DETECTION",
            "Detect chapters",
            Some("Scan for scene changes in the background")
        )
    );
    assert!(detect.can_detect);

    let mut detector = ChapterDetector::default();
    detector.observe_source(Some("/media/clip.mkv"));
    assert_eq!(
        detector.begin(),
        DetectOutcome::Unavailable {
            message: "Scene detection isn't available yet"
        }
    );
    let unavailable = live_view(Some(1.0), Some(8.0), &[], detector.state());
    let status = unavailable.detection.expect("status stays in the section");
    assert_eq!(status.title, "Scene detection isn't available yet");
    assert!(!status.can_detect);

    let stream = project_chapters_view(
        Some(SourceKind::Url),
        Some(1.0),
        None,
        &[],
        &[(5.0, Some("ignored".to_owned()))],
        false,
        chapter_math::ChapterDetection::Idle,
    );
    assert_eq!(
        stream.empty_message.as_deref(),
        Some("No chapters in this media yet.")
    );
    assert!(!stream.bookmarks_supported, "a stream shows no bookmarks");
}

#[test]
fn interval_preview_covers_interval_detection_and_bookmark_sources() {
    let sample = side_panel_interval_preview_sample();
    assert!(sample.chapters.is_empty());
    assert_eq!(sample.chapters_view.markers.len(), 12);
    assert!(
        sample
            .chapters_view
            .detection
            .as_ref()
            .is_some_and(|row| row.can_detect)
    );
    assert!(sample.current_file.is_some());
    assert!(!sample.chapters_view.bookmarks.is_empty());
}

#[test]
fn current_chapter_follows_the_playhead_through_the_session_view() {
    let chapters = vec![
        Chapter {
            index: 0,
            time: 0.0,
            title: None,
        },
        Chapter {
            index: 1,
            time: 100.0,
            title: None,
        },
        Chapter {
            index: 2,
            time: 200.0,
            title: None,
        },
    ];
    let current = |position| {
        live_view(
            position,
            Some(300.0),
            &chapters,
            chapter_math::ChapterDetection::Idle,
        )
        .current_index
    };

    assert_eq!(current(Some(150.0)), Some(1));
    assert_eq!(current(Some(250.0)), Some(2));
    // Before the first chapter, on a missing position, and on a non-finite
    // position there is no current chapter to highlight.
    assert_eq!(current(Some(-5.0)), None);
    assert_eq!(current(None), None);
    assert_eq!(current(Some(f64::NAN)), None);
    let view = live_view(
        Some(150.0),
        Some(300.0),
        &chapters,
        chapter_math::ChapterDetection::Idle,
    );
    assert!(view.chapters[1].is_current);
    assert_eq!(view.chapters[1].title, "Chapter 2");
    assert_eq!(view.chapters[1].time_label, "01:40");
}

#[test]
fn pin_uses_the_wayland_window_menu_and_direct_x11_requests() {
    assert_eq!(
        always_on_top_backend("GdkX11Display"),
        AlwaysOnTopBackend::X11Ewmh
    );
    assert_eq!(
        always_on_top_backend("GdkWaylandDisplay"),
        AlwaysOnTopBackend::WaylandMenu
    );
    for display in ["GdkBroadwayDisplay", ""] {
        assert_eq!(
            always_on_top_backend(display),
            AlwaysOnTopBackend::Unavailable,
            "{display}"
        );
    }
}

#[test]
fn native_display_interop_is_requested_only_for_wayland() {
    assert!(is_wayland_display("GdkWaylandDisplay"));
    for display in ["GdkX11Display", "GdkBroadwayDisplay", ""] {
        assert!(!is_wayland_display(display), "{display}");
    }
}

#[test]
fn track_label_shows_tags_without_a_selection_prefix() {
    // Selection is shown by the row's leading check, so the label must never
    // prepend "On " (which used to shift long titles and break alignment).
    let subtitle = Track {
        id: 3,
        kind: TrackKind::Subtitle,
        selected: true,
        external: true,
        external_filename: Some("/tmp/example.srt".to_owned()),
        default: false,
        title: Some("English (SDH)".to_owned()),
        lang: None,
        codec: None,
        audio_channels: None,
    };
    assert_eq!(track_label(&subtitle), "English (SDH) · SRT · External");

    let audio = Track {
        id: 1,
        kind: TrackKind::Audio,
        selected: true,
        external: false,
        external_filename: None,
        default: true,
        title: Some("English".to_owned()),
        lang: None,
        codec: Some("eac3".to_owned()),
        audio_channels: Some("5.1".to_owned()),
    };
    assert_eq!(track_label(&audio), "English · 5.1 · EAC3");
}

#[test]
fn subtitle_search_source_reports_explicit_no_track_and_format_states() {
    assert_eq!(
        selected_subtitle_search_source(&[], None, Some(Path::new("/media/Episode 1.mkv"))),
        SubtitleSearchSource::NoActiveTrack
    );

    let embedded = Track {
        id: 3,
        kind: TrackKind::Subtitle,
        selected: true,
        external: false,
        external_filename: None,
        default: false,
        title: Some("English".to_owned()),
        lang: None,
        codec: Some("subrip".to_owned()),
        audio_channels: None,
    };
    assert_eq!(
        selected_subtitle_search_source(&[embedded], None, Some(Path::new("/media/Episode 1.mkv"))),
        SubtitleSearchSource::NotExternal
    );

    let unsupported = Track {
        id: 4,
        kind: TrackKind::Subtitle,
        selected: true,
        external: true,
        external_filename: Some("/tmp/Episode 1.ass".to_owned()),
        default: false,
        title: Some("English".to_owned()),
        lang: None,
        codec: Some("ass".to_owned()),
        audio_channels: None,
    };
    assert_eq!(
        selected_subtitle_search_source(
            &[unsupported],
            None,
            Some(Path::new("/media/Episode 1.mkv"))
        ),
        SubtitleSearchSource::UnsupportedFormat
    );
}

#[test]
fn subtitle_search_source_resolves_relative_primary_external_track() {
    let primary = Track {
        id: 4,
        kind: TrackKind::Subtitle,
        selected: true,
        external: true,
        external_filename: Some("subs/Episode 1.srt".to_owned()),
        default: false,
        title: Some("English".to_owned()),
        lang: None,
        codec: Some("subrip".to_owned()),
        audio_channels: None,
    };
    let secondary = Track {
        id: 5,
        external_filename: Some("subs/Episode 1.es.lrc".to_owned()),
        ..primary.clone()
    };

    assert_eq!(
        selected_subtitle_search_source(
            &[secondary, primary.clone()],
            Some(5),
            Some(Path::new("/media/Episode 1.mkv"))
        ),
        SubtitleSearchSource::Available(PathBuf::from("/media/subs/Episode 1.srt"))
    );
    assert_eq!(
        selected_subtitle_search_source(&[primary], None, None),
        SubtitleSearchSource::MissingPath
    );
}

#[test]
fn player_popovers_keep_their_canonical_independent_widths() {
    assert_eq!(PlayerPopoverKind::Speed.width(), 120);
    assert_eq!(PlayerPopoverKind::Subtitles.width(), 262);
    assert_eq!(PlayerPopoverKind::Audio.width(), 248);
    assert_eq!(PlayerPopoverKind::More.width(), COMMAND_POPOVER_WIDTH);

    let quick_widths = [
        PlayerPopoverKind::Speed.width(),
        PlayerPopoverKind::Subtitles.width(),
        PlayerPopoverKind::Audio.width(),
    ];
    assert!(!quick_widths.contains(&PlayerPopoverKind::More.width()));
    assert_eq!(
        PlayerPopoverKind::More.width(),
        PlayerPopoverKind::AdvancedCommands.width()
    );
}

#[test]
fn more_and_context_menu_share_one_registry_renderer_and_dispatcher() {
    let source = include_str!("track_popovers.rs");
    let controls = include_str!("controls.rs");
    assert_eq!(
        source
            .matches("pub(crate) fn populate_command_popover(")
            .count(),
        1
    );
    assert_eq!(
        source
            .matches("pub(crate) fn dispatch_player_command_action(")
            .count(),
        1
    );
    assert!(source.contains("player_commands::resolve_player_commands(surface"));
    assert!(source.contains("player_commands::filter_player_commands(commands, query)"));
    assert!(controls.contains("PlayerCommandSurface::More"));

    let player_clicks = include_str!("mpv_bridge.rs");
    assert!(player_clicks.contains("context_click.set_button(gdk::BUTTON_SECONDARY)"));
    assert!(player_clicks.contains("context_root.pick(x, y, gtk::PickFlags::INSENSITIVE)"));
    assert!(player_clicks.contains("player_context_menu_target_is_interactive("));
    assert!(player_clicks.contains("show_player_context_menu("));
    assert!(player_clicks.contains("popover.set_parent(player_root)"));
    assert!(player_clicks.contains("connect_popover_chrome_pin(&popover, chrome)"));
    assert!(player_clicks.contains("PlayerCommandSurface::ContextMenu"));
    assert!(player_clicks.contains("populate_command_popover("));

    let window = include_str!("window.rs");
    assert!(window.contains("connect_player_context_menu("));
}

#[test]
fn shared_command_renderer_uses_the_curated_two_level_core_model() {
    let source = include_str!("track_popovers.rs");
    assert!(source.contains("player_commands::PLAYER_COMMAND_MENU_TOP_LEVEL"));
    assert!(source.contains("PlayerCommandMenuEntry::Command(id)"));
    assert!(source.contains("PlayerCommandMenuEntry::Submenu(page)"));
    assert!(source.contains("PlayerCommandMenuEntry::Separator"));
    assert!(source.contains("page.commands()"));
    assert!(source.contains("close-media-top-level=true"));
    assert!(source.contains("OKP_ASSERT_COMMAND_MENU_FIT"));
}

#[test]
fn command_menu_search_is_a_single_shared_compact_entry_with_icon() {
    let source = include_str!("track_popovers.rs");
    // The shared component is a plain GtkEntry with a deliberate primary icon so
    // CSS fully owns the icon/placeholder spacing and alignment.
    assert!(source.contains("fn player_command_search_entry()"));
    assert!(source.contains("gtk::Entry::new()"));
    assert!(source.contains("gtk::EntryIconPosition::Primary"));
    assert!(source.contains("\"okp-system-search-symbolic\""));
    assert!(source.contains("set_icon_tooltip_text(gtk::EntryIconPosition::Primary"));
    assert!(source.contains("gtk::AccessibleRole::SearchBox"));
    assert!(!source.contains("gtk::SearchEntry::new()"));

    // The search is wired into the shared command surface via connect_changed
    // so keyboard/focus/activation behavior stays intact.
    assert!(
        source
            .contains("search.connect_changed(move |entry| render_changed(entry.text().as_str()))")
    );

    // Both entry points (three-dots menu and right-click) use the same renderer.
    assert!(source.contains("populate_command_popover("));
    let controls = include_str!("controls.rs");
    assert!(controls.contains("PlayerCommandSurface::More"));
    let bridge = include_str!("mpv_bridge.rs");
    assert!(bridge.contains("PlayerCommandSurface::ContextMenu"));

    // High-contrast state is propagated to the popover alongside dark mode.
    let window = include_str!("window.rs");
    assert!(window.contains("pub(crate) fn idle_theme_is_high_contrast()"));
    assert!(source.contains("idle_theme_is_high_contrast()"));
    assert!(source.contains("popover.add_css_class(\"is-high-contrast\")"));

    let css = include_str!("css.rs");
    // Compact height/radius proportional to command rows, deliberate left padding
    // for the icon, and shared design tokens for every state.
    assert!(css.contains("entry.okp-command-search {"));
    assert!(css.contains("min-height: 24px;"));
    assert!(css.contains("padding: 4px 10px 4px 0;"));
    assert!(css.contains("border-radius: 6px;"));
    assert!(css.contains("entry.okp-command-search > image {"));
    assert!(css.contains("entry.okp-command-search > text > placeholder {"));
    assert!(css.contains("entry.okp-command-search:hover {"));
    assert!(css.contains("entry.okp-command-search:disabled {"));
    assert!(css.contains("popover.okp-command-popover.is-dark entry.okp-command-search:hover {"));
    assert!(
        css.contains("popover.okp-command-popover.is-high-contrast entry.okp-command-search {")
    );
    assert!(css.contains(
        "popover.okp-command-popover.is-dark.is-high-contrast entry.okp-command-search,"
    ));

    // Deterministic visual-smoke seams cover the normal 340 px surface and the
    // work-area-bounded narrow surface without requiring loaded media.
    assert!(window.contains("OKP_OPEN_MORE_POPOVER_ON_STARTUP"));
    assert!(window.contains("OKP_NARROW_COMMAND_PREVIEW"));
    assert!(bridge.contains("has_media || seek_preview || command_preview"));
}

#[test]
fn video_geometry_toasts_report_the_applied_core_state() {
    let mut geometry = VideoGeometry::default();
    geometry.apply(VideoGeometryAction::ZoomIn);
    assert_eq!(
        video_geometry_message(VideoGeometryAction::ZoomIn, geometry),
        "Zoom: 125%"
    );

    geometry.apply(VideoGeometryAction::RotateClockwise);
    assert_eq!(
        video_geometry_message(VideoGeometryAction::RotateClockwise, geometry),
        "Rotation: 90°"
    );

    geometry.apply(VideoGeometryAction::ToggleDeinterlace);
    assert_eq!(
        video_geometry_message(VideoGeometryAction::ToggleDeinterlace, geometry),
        "Deinterlace on"
    );
}

#[test]
fn compact_mode_keeps_the_render_surface_and_restores_standard_chrome() {
    let compact = include_str!("compact_mode.rs");
    for required in [
        "okp-view-restore-symbolic",
        "okp-window-close-symbolic",
        "okp-media-playback-start-symbolic",
        "okp-compact-seek",
        "COMPACT_DEFAULT_SHORT_EDGE",
        "COMPACT_MIN_SHORT_EDGE",
        "set_window_always_on_top(&self.window, true)",
        "self.standard_chrome.set_visible(!compact)",
        "self.chrome.set_surface_suppressed(compact)",
        "close_current_media(&close_state, &close_toast)",
        "restore_compact_mode",
    ] {
        assert!(
            compact.contains(required),
            "missing compact seam: {required}"
        );
    }
    assert!(!compact.contains("Mpv::new"));
    assert!(!compact.contains("load_media_path"));

    let window = include_str!("window.rs");
    assert!(window.contains("connect_mpv(&video_host"));
    assert!(window.contains("CompactMode::build("));
    assert_eq!(window.matches("connect_mpv(&video_host").count(), 1);

    let css = include_str!("css.rs");
    for required in [
        "border-radius: 14px;",
        "min-width: 28px;",
        "min-height: 28px;",
        "background: rgba(22, 22, 25, 0.56);",
        "background: @okp_dark_accent;",
        "min-width: 80px;",
        "min-height: 20px;",
        "font-feature-settings: 'tnum';",
        "is-reduced-transparency",
        "is-high-contrast",
    ] {
        assert!(css.contains(required), "missing compact CSS: {required}");
    }
}

#[test]
fn player_context_menu_preserves_control_and_popover_interactions() {
    let player_clicks = include_str!("mpv_bridge.rs");
    for blocker in [
        "gtk::Button",
        "gtk::MenuButton",
        "gtk::Scale",
        "gtk::Scrollbar",
        "gtk::Entry",
        "gtk::TextView",
        "gtk::SpinButton",
        "gtk::DropDown",
        "gtk::Switch",
        "gtk::ListBoxRow",
        "gtk::Popover",
        "okp-time-label",
        "okp-timeline",
        "okp-volume-control",
        "okp-up-next-panel",
        "okp-resize-handle",
    ] {
        assert!(
            player_clicks.contains(blocker),
            "missing context-menu interaction blocker: {blocker}"
        );
    }
    assert!(player_clicks.contains("gesture.set_state(gtk::EventSequenceState::Claimed)"));
    assert!(player_clicks.contains("gtk::PropagationPhase::Bubble"));
    assert!(!player_clicks.contains("video_area.add_controller(context_click)"));
}

#[test]
fn player_window_move_drags_the_whole_non_interactive_surface() {
    // A left-drag that clears the shared threshold anywhere on a non-OSC surface
    // begins a compositor-native move; short clicks stay play/pause and a
    // stationary double-click stays fullscreen. The gesture policy is verified
    // in okp-core; here we lock the shell wiring that feeds it.
    let bridge = include_str!("mpv_bridge.rs");
    assert!(bridge.contains("pub(crate) fn connect_player_window_move("));
    // Left-button drag with a movement threshold, not an immediate press grab.
    assert!(bridge.contains("gtk::GestureDrag::new()"));
    assert!(bridge.contains("drag.set_button(gdk::BUTTON_PRIMARY)"));
    assert!(bridge.contains("video_click::window_drag_action("));
    assert!(bridge.contains("video_click::WindowDragAction::BeginMove"));
    assert!(bridge.contains("begin_native_window_move_from_drag("));
    // Reuse the right-click interactive classifier at press time so OSC/sliders/
    // buttons/panels keep their input, and fail safe when the pick is missing.
    assert!(bridge.contains("player_context_menu_target_is_interactive("));
    assert!(bridge.contains(".unwrap_or(true)"));
    // Fullscreen/maximized guards and compact-mode handoff.
    assert!(bridge.contains("move_window.is_fullscreen()"));
    assert!(bridge.contains("move_window.is_maximized()"));
    assert!(bridge.contains("window_compact_mode_active(&move_window)"));
    // A shared one-shot suppressor prevents the drag release from becoming
    // play/pause if the compositor cancels first.
    assert!(
        bridge.contains("click.connect_pressed(move |_, _, _, _| reset_suppression.set(false))")
    );
    assert!(bridge.contains("video-click-suppressed-by-window-drag"));
    // Both normal completion and cancellation release the per-drag state without
    // unwrap/expect paths that could abort inside a GTK callback.
    assert!(bridge.contains("drag.connect_drag_end"));
    assert!(bridge.contains("drag.connect_cancel"));

    let move_wiring = bridge
        .split("pub(crate) fn connect_player_window_move(")
        .nth(1)
        .and_then(|tail| {
            tail.split("pub(crate) fn player_context_menu_target_is_interactive(")
                .next()
        })
        .expect("player window move function");
    assert!(!move_wiring.contains(".unwrap()"));
    assert!(!move_wiring.contains(".expect("));
    assert!(move_wiring.contains("begin_native_window_move_from_drag("));

    let window = include_str!("window.rs");
    let handoff = window
        .split("pub(crate) fn begin_native_window_move_from_drag(")
        .nth(1)
        .and_then(|tail| tail.split("/// Smallest client").next())
        .expect("native drag handoff helper");
    assert!(handoff.contains("let wayland = is_wayland_display(display.type_().name())"));
    let wayland_handoff = handoff
        .split("if wayland {")
        .nth(1)
        .and_then(|tail| tail.split("return true;").next())
        .expect("Wayland native move branch");
    assert!(wayland_handoff.contains("toplevel.begin_move(&device, button, 0.0, 0.0, timestamp)"));
    assert!(!wayland_handoff.contains("gesture.set_state("));
    assert!(!wayland_handoff.contains("gesture.reset()"));
    assert!(!wayland_handoff.contains("glib::idle_add_local_once"));
    let x11_handoff = handoff
        .split("return true;")
        .nth(1)
        .expect("X11 native move branch");
    assert!(x11_handoff.contains("let Some((widget_x, widget_y)) = gesture.start_point()"));
    assert!(x11_handoff.contains("let Some(drag_widget) = gesture.widget()"));
    assert!(x11_handoff.contains("drag_widget.compute_point(window, &widget_point)"));
    assert!(x11_handoff.contains("window.surface_transform()"));
    let claim = x11_handoff
        .find("gesture.set_state(gtk::EventSequenceState::Claimed)")
        .expect("gesture claim");
    let begin_move = x11_handoff
        .find("toplevel.begin_move(")
        .expect("native move handoff");
    assert!(
        claim < begin_move,
        "claim the click sequence before handing the live drag to the compositor"
    );
    // The press-coordinate contract survives the backend split: neither branch
    // may fall back to the threshold-crossing position, and neither may reset the
    // controller — that cancels the sequence while the compositor owns the move.
    assert!(!handoff.contains("bounding_box_center()"));
    assert!(!handoff.contains("gesture.reset()"));
    assert!(!handoff.contains("glib::idle_add_local_once"));
    assert!(bridge.contains("drag.connect_drag_begin"));
    assert!(bridge.contains("begin_moving.replace(false)"));
    assert!(bridge.contains("let drag_sequence = Rc::new(Cell::new(0_u64))"));
    assert!(
        bridge
            .contains("interaction: player-window-move-begin sequence={sequence} recovered-stale=")
    );
    assert!(bridge.contains("interaction: player-window-move sequence={}"));
    assert!(bridge.contains("interaction: player-window-move-end sequence={}"));
    assert!(bridge.contains("interaction: player-window-move-cancel sequence={}"));

    assert!(
        window.contains("let suppress_video_click = connect_player_window_move(&overlay, &window)")
    );
    assert!(window.contains("suppress_video_click,"));
}

#[test]
fn player_shift_resize_owns_pointer_geometry_without_configure_feedback() {
    let window = include_str!("window.rs");
    for required in [
        "gtk::GestureDrag::new()",
        "connect_drag_begin",
        "connect_drag_update",
        "connect_drag_end",
        "connect_modifiers",
        "gdk::ModifierType::SHIFT_MASK",
        "aspect_resize::client_max_for_anchor(",
        "session.resolve(pointer)",
        "update_window.set_default_size(",
        "move_resize_player_window_on_x11(",
        "current_pointer_position_on_x11(",
        "current_drag_pointer(",
        "event.position()?",
        "move |gesture, _offset_x, _offset_y|",
    ] {
        assert!(window.contains(required), "missing resize seam: {required}");
    }
    assert!(!window.contains("size.set_size(resolved.width, resolved.height)"));
    assert!(!window.contains("x: offset_x"));
    assert!(!window.contains("y: offset_y"));
    for edge in [
        "gdk::SurfaceEdge::North",
        "gdk::SurfaceEdge::South",
        "gdk::SurfaceEdge::West",
        "gdk::SurfaceEdge::East",
        "gdk::SurfaceEdge::NorthWest",
        "gdk::SurfaceEdge::NorthEast",
        "gdk::SurfaceEdge::SouthWest",
        "gdk::SurfaceEdge::SouthEast",
    ] {
        assert!(window.contains(edge), "missing resize edge: {edge}");
    }
}

#[test]
fn subtitle_delay_projection_drives_quick_popover_and_settings_refresh() {
    // Both visible surfaces retain the exact projected delay instead of
    // immediately replacing it with the asynchronous mpv observer snapshot.
    let quick_popover = include_str!("track_popovers.rs");
    assert!(quick_popover.contains("button_delay.set(applied_delay)"));
    assert!(quick_popover.contains("format_label(applied_delay)"));

    let settings = include_str!("settings_pages.rs");
    assert!(settings.contains("projected_delay.set(applied_delay)"));
    assert!(settings.contains("format_label(projected_delay.get())"));

    let target = subtitle_delay_target(-0.25, SubtitleAdjustment::Delay(0.05))
        .expect("delay adjustment should produce an exact target");
    assert_eq!(target, -0.2);

    let next_target = subtitle_delay_target(target, SubtitleAdjustment::Delay(0.05))
        .expect("rapid delay adjustments should accumulate from the projection");
    okp_test_fixtures::assert_close(next_target, -0.15, f64::EPSILON);
}

#[test]
fn subtitle_presentation_surfaces_stay_curated_and_width_safe() {
    let settings = include_str!("settings_pages.rs");
    for choice in [
        "Small",
        "Normal",
        "Large",
        "Standard",
        "Raised",
        "High contrast",
    ] {
        assert!(
            settings.contains(choice),
            "missing Settings choice {choice}"
        );
    }
    assert!(settings.contains("okp-settings-choice-tabs"));
    assert!(!settings.contains("okp-settings-segmented"));
    assert!(!settings.contains("sub-border-size"));
    assert!(!settings.contains("sub-back-color"));

    let popover = include_str!("track_popovers.rs");
    assert!(popover.contains("compact_subtitle_size_row"));
    assert!(popover.contains("compact_subtitle_style_row"));
    assert!(popover.contains("subtitle_preset_status_label"));
    assert!(popover.contains("More in Settings → Subtitles"));
    assert_eq!(subtitle_style_label("Default"), "Default");
    assert_eq!(subtitle_style_label("Contrast"), "High contrast");
    assert_eq!(format_scale(1.4), "140%");

    let css = include_str!("css.rs");
    assert!(css.contains(".okp-quick-style-row"));
    assert!(css.contains(".okp-subtitle-preset-status"));
    assert!(css.contains(".okp-settings-hint"));
}

#[test]
fn online_subtitle_reservation_is_visible_and_has_no_dispatch_path() {
    let popover = include_str!("track_popovers.rs");
    assert!(popover.contains("OnlineSubtitleSearchContext::reserved("));
    assert!(popover.contains("Find subtitles online…"));

    let button_start = popover
        .find("pub(crate) fn online_subtitle_button(")
        .expect("online subtitle button should remain in the shared subtitle popover");
    let button_end = popover[button_start..]
        .find("#[derive(Clone, Copy)]")
        .map(|offset| button_start + offset)
        .expect("online subtitle button should end before the action-icon declaration");
    let button = &popover[button_start..button_end];

    assert!(button.contains("button.set_sensitive(false)"));
    assert!(button.contains("state.message()"));
    assert!(!button.contains("connect_clicked"));
}

#[test]
fn scribe_subtitle_reservation_is_shared_by_quick_context_and_settings_paths() {
    let state = PlayerState::default();
    let presentation = scribe_subtitle_presentation(&state);

    assert_eq!(presentation.label, "Generate subtitles…");
    assert_eq!(presentation.badge, "SOON");
    assert!(!presentation.can_generate);
    assert!(!presentation.can_cancel);
    assert!(presentation.message.contains("No network request"));

    let popover = include_str!("track_popovers.rs");
    assert!(popover.contains("append_scribe_subtitle_rows("));
    assert!(popover.contains("Id::Subtitles =>"));
    assert!(popover.contains("populate_subtitle_popover(popover, parent"));

    let settings = include_str!("settings_pages.rs");
    assert!(settings.contains("scribe_subtitle_presentation(&state.borrow())"));
    assert!(settings.contains("Cancel generation"));
}

#[test]
fn scribe_subtitle_placeholder_can_queue_progress_and_cancel_without_transport() {
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/media/Movie.mkv")),
        scribe_subtitles: scribe_subtitles::ScribeSubtitleState::new(
            scribe_subtitles::ScribeSubtitleConfig::supported("https://scribe.example.invalid"),
        ),
        ..PlayerState::default()
    }));

    assert!(scribe_subtitle_presentation(&state.borrow()).can_generate);
    assert_eq!(begin_scribe_subtitle_generation(&state), Ok(()));
    assert_eq!(
        begin_scribe_subtitle_generation(&state),
        Err(scribe_subtitles::ScribeSubtitleBeginError::AlreadyActive)
    );

    let queued = scribe_subtitle_presentation(&state.borrow());
    assert_eq!(queued.badge, "QUEUED");
    assert!(queued.show_progress);
    assert!(queued.can_cancel);
    assert!(!queued.can_generate);

    assert!(
        state
            .borrow_mut()
            .scribe_subtitles
            .mark_in_progress(Some(37))
    );
    let progress = scribe_subtitle_presentation(&state.borrow());
    assert_eq!(progress.badge, "37%");
    assert!(progress.message.contains("37% complete"));

    assert!(cancel_scribe_subtitle_generation(&state));
    let canceled = scribe_subtitle_presentation(&state.borrow());
    assert_eq!(canceled.badge, "CANCELED");
    assert!(!canceled.show_progress);
    assert!(!canceled.can_cancel);
    assert!(canceled.can_generate);
    assert_eq!(
        state.borrow().scribe_subtitles.network_endpoint(false),
        None
    );
}

#[test]
fn subtitle_preset_surfaces_explain_native_supported_and_fallback_states() {
    use okp_core::subtitle_tracks::{SubtitlePresetApplicability, SubtitlePresetFormat};

    let ass = SubtitlePresetApplicability::NativeStyle(SubtitlePresetFormat::Ass);
    assert_eq!(
        subtitle_preset_status_text(ass),
        "ASS native style; OK Player preset is not applied."
    );
    assert!(settings_subtitle_preset_hint(ass).contains("authored native styling"));

    let srt = SubtitlePresetApplicability::Applies(SubtitlePresetFormat::SubRip);
    assert_eq!(
        subtitle_preset_status_text(srt),
        "OK Player preset applies to this SRT track."
    );
    assert!(settings_subtitle_preset_hint(srt).contains("uses the selected"));

    let unknown = SubtitlePresetApplicability::Unsupported(SubtitlePresetFormat::Unknown);
    assert_eq!(
        subtitle_preset_status_text(unknown),
        "Style support is unavailable for this subtitle format."
    );
    assert!(settings_subtitle_preset_hint(unknown).contains("unavailable"));

    assert_eq!(
        subtitle_preset_status_text(SubtitlePresetApplicability::NoActiveTrack),
        "Select a subtitle track to use style presets."
    );
}

#[test]
fn subtitle_presentation_overrides_persist_the_applied_values() {
    let target = subtitle_delay_target(-0.25, SubtitleAdjustment::Delay(0.05))
        .expect("delay adjustment should produce an exact target");

    let observed = history::PlaybackPreferences {
        subtitle_delay: Some(-0.25),
        subtitle_scale: Some(1.2),
        audio_delay: Some(0.1),
        ..history::PlaybackPreferences::default()
    };

    let persisted = playback_preferences_with_overrides(observed, Some(target), Some(1.4), None);

    assert_eq!(persisted.subtitle_delay, Some(-0.2));
    assert_eq!(persisted.subtitle_scale, Some(1.4));
    assert_eq!(persisted.audio_delay, Some(0.1));
}

#[test]
fn new_source_load_resets_global_subtitle_scale_before_dispatch() {
    let mut mpv = Mpv::new().expect("libmpv must be loadable for the source-boundary test");
    mpv.start_event_pump();
    mpv.set_subtitle_scale(1.4)
        .expect("per-file subtitle size should apply");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while (mpv.observed_subtitle_scale() - 1.4).abs() >= 0.005
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!((mpv.observed_subtitle_scale() - 1.4).abs() < 0.005);

    let mut dispatched = false;
    load_new_source_with_global_subtitle_scale(&mpv, 1.0, |mpv| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while (mpv.observed_subtitle_scale() - 1.0).abs() >= 0.005
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!((mpv.observed_subtitle_scale() - 1.0).abs() < 0.005);
        dispatched = true;
        Ok(())
    })
    .expect("source load should dispatch after the reset");

    assert!(dispatched);

    // The way every open takes: the size of the last file does not stay for the next one.
    mpv.set_subtitle_scale(1.4)
        .expect("per-file subtitle size should apply");
    let state = Rc::new(RefCell::new(PlayerState {
        mpv: Some(mpv),
        ..PlayerState::default()
    }));
    let becomes = |scale: f64| {
        let observed = || {
            let state = state.borrow();
            state.mpv.as_ref().unwrap().observed_subtitle_scale()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while (observed() - scale).abs() >= 0.005 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!((observed() - scale).abs() < 0.005, "{}", observed());
    };
    becomes(1.4);
    load_media_path(&state, PathBuf::from("/media/next.mkv"));
    becomes(1.0);
}

#[test]
fn remembered_playback_choices_apply_through_the_gtk_load_path_and_keep_global_volume() {
    let mut mpv = Mpv::new().expect("libmpv is required");
    mpv.start_event_pump();
    mpv.set_volume(42.0).unwrap();
    let path = PathBuf::from("fixture.mkv");
    let source = PlaylistItem::Local(path.clone());
    let state = Rc::new(RefCell::new(PlayerState {
        mpv: Some(mpv),
        current_file: Some(path),
        pending_preferences: Some((
            source,
            history::PlaybackPreferences {
                volume: Some(86.0),
                speed: Some(1.5),
                subtitle_scale: Some(1.25),
                ..history::PlaybackPreferences::default()
            },
        )),
        ..PlayerState::default()
    }));

    try_pending_playback_preferences(&state);
    let state = state.borrow();
    assert!(state.pending_preferences.is_none());
    let mpv = state.mpv.as_ref().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let close = |actual: Option<f64>, target: f64| {
        actual.is_some_and(|value| (value - target).abs() < 0.005)
    };
    loop {
        let observed = mpv.observed_playback_state();
        if close(observed.volume, 42.0)
            && close(observed.speed, 1.5)
            && close(Some(mpv.observed_subtitle_scale()), 1.25)
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{observed:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn player_popovers_have_scoped_presenter_classes() {
    assert_eq!(PlayerPopoverKind::Speed.css_class(), "okp-speed-popover");
    assert_eq!(
        PlayerPopoverKind::Subtitles.css_class(),
        "okp-subtitle-popover"
    );
    assert_eq!(PlayerPopoverKind::Audio.css_class(), "okp-audio-popover");
    assert_eq!(PlayerPopoverKind::More.css_class(), "okp-command-popover");
    assert_eq!(
        PlayerPopoverKind::AdvancedCommands.css_class(),
        "okp-command-popover"
    );
}

#[test]
fn subtitle_track_label_distinguishes_webvtt_srt_and_native_styled_sources() {
    let webvtt = Track {
        id: 3,
        kind: TrackKind::Subtitle,
        selected: true,
        external: true,
        external_filename: Some("/tmp/example.vtt".to_owned()),
        default: false,
        title: Some("English".to_owned()),
        lang: Some("eng".to_owned()),
        codec: Some("webvtt".to_owned()),
        audio_channels: None,
    };
    assert_eq!(track_label(&webvtt), "English · WebVTT · External");

    let srt = Track {
        id: 4,
        codec: Some("subrip".to_owned()),
        ..webvtt.clone()
    };
    assert_eq!(track_label(&srt), "English · SRT · External");

    let embedded = Track {
        id: 5,
        external: false,
        external_filename: None,
        default: true,
        codec: Some("ass".to_owned()),
        ..webvtt
    };
    assert_eq!(
        track_label(&embedded),
        "English · ASS · Native style · Default"
    );

    let external_ssa = Track {
        id: 6,
        external: true,
        external_filename: Some("/tmp/example.ssa".to_owned()),
        default: false,
        codec: Some("ass".to_owned()),
        ..embedded
    };
    assert_eq!(
        track_label(&external_ssa),
        "English · SSA · Native style · External"
    );
}

#[test]
fn subtitle_track_label_names_and_flags_image_tracks() {
    // A PGS Blu-ray track the shell wires through the core classifier: named
    // cleanly and flagged Image so the picker never reads it as a text track the
    // appearance presets could restyle.
    let pgs = Track {
        id: 3,
        kind: TrackKind::Subtitle,
        selected: false,
        external: false,
        external_filename: None,
        default: true,
        title: Some("English SDH".to_owned()),
        lang: Some("eng".to_owned()),
        codec: Some("hdmv_pgs_subtitle".to_owned()),
        audio_channels: None,
    };
    assert_eq!(track_label(&pgs), "English SDH · PGS · Image · Default");

    let vobsub = Track {
        id: 4,
        title: None,
        lang: Some("fre".to_owned()),
        external: true,
        external_filename: Some("/tmp/movie.fr.sub".to_owned()),
        default: false,
        codec: Some("dvd_subtitle".to_owned()),
        ..pgs.clone()
    };
    assert_eq!(track_label(&vobsub), "fre · VobSub · Image · External");

    // A neighbouring SRT track keeps its text label with no Image flag.
    let srt = Track {
        id: 5,
        codec: Some("subrip".to_owned()),
        ..pgs
    };
    assert!(!track_label(&srt).contains("Image"));
}

#[test]
fn audio_track_label_surfaces_language_and_format_tags() {
    // A named commentary track keeps its title but now also exposes the
    // language code alongside the channel layout and codec.
    let commentary = Track {
        id: 2,
        kind: TrackKind::Audio,
        selected: false,
        external: false,
        external_filename: None,
        default: false,
        title: Some("Director's Commentary".to_owned()),
        lang: Some("eng".to_owned()),
        codec: Some("ac3".to_owned()),
        audio_channels: Some("2.0".to_owned()),
    };
    assert_eq!(
        track_label(&commentary),
        "Director's Commentary · ENG · 2.0 · AC3"
    );

    // An untitled foreign track falls back to its language code as the name and
    // does not repeat it as a trailing tag.
    let untitled = Track {
        id: 3,
        kind: TrackKind::Audio,
        selected: true,
        external: false,
        external_filename: None,
        default: false,
        title: None,
        lang: Some("jpn".to_owned()),
        codec: Some("aac".to_owned()),
        audio_channels: Some("5.1".to_owned()),
    };
    assert_eq!(track_label(&untitled), "jpn · 5.1 · AAC");
}

#[test]
fn audio_delay_toast_mirrors_the_subtitle_readout_with_its_own_label() {
    assert_eq!(audio_delay_toast(0.25), "Audio delay: +250 ms");
    assert_eq!(audio_delay_toast(-0.125), "Audio delay: -125 ms");
    assert_eq!(audio_delay_toast(0.0), "Audio delay: 0 ms");
}

#[test]
fn side_panel_preview_sample_covers_chapters_and_queue() {
    let sample = side_panel_preview_sample();

    assert!(sample.has_media);
    let current_file = sample
        .current_file
        .clone()
        .expect("preview has current file");

    // The Chapters surface must exercise the current-chapter state and a long
    // title that has to ellipsize inside the panel.
    let current = sample
        .chapters_view
        .current_index
        .expect("preview marks a current chapter");
    assert!(current < sample.chapters.len());
    assert!(
        sample.chapters.iter().any(|chapter| chapter
            .title
            .as_deref()
            .is_some_and(|title| title.len() > 40)),
        "a long chapter name should be present to prove ellipsize",
    );

    // The Up Next surface must exercise the played-behind, now-playing, and next
    // rows, so the current item sits in the middle of the queue (not first), and
    // the queue mixes local files with a stream URL for the file/URL treatment.
    let current_index = sample
        .playlist
        .iter()
        .position(|item| item.is_current(sample.current_file.as_deref(), None))
        .expect("current file is in the queue");
    assert!(
        current_index > 0 && current_index + 1 < sample.playlist.len(),
        "current item should have both a behind row and a next row around it",
    );
    assert_eq!(
        sample.playlist[current_index],
        PlaylistItem::Local(current_file)
    );
    assert!(
        sample
            .playlist
            .iter()
            .any(|item| matches!(item, PlaylistItem::Local(_)))
    );
    assert!(
        sample
            .playlist
            .iter()
            .any(|item| matches!(item, PlaylistItem::Url(_)))
    );
}

#[test]
fn side_panel_redline_matches_the_shipped_player_contract() {
    assert_eq!(SIDE_PANEL_WIDTH, 316);
    assert_eq!(SIDE_PANEL_TOP_INSET, 44);
    assert_eq!(SIDE_PANEL_BOTTOM_INSET, 114);
    assert_eq!(SIDE_PANEL_TRANSITION_MS, 250);
}

#[test]
fn side_panel_empty_up_next_sample_covers_the_short_queue_state() {
    // The PRD §2.6 "Empty (single URL / no folder)" state is what the Up Next
    // panel renders for a stream with no folder queue: the lone now-playing URL
    // pinned plus the "Add files to queue" affordance. The fixture must be a
    // single-item URL queue with no chapters and no bookmarks so the visual
    // smoke shot exercises exactly that short-queue path (and not the multi-item
    // queue or the chapters surface).
    let sample = side_panel_empty_up_next_sample();

    assert!(sample.has_media);
    assert!(sample.current_file.is_none());
    let url = sample
        .current_url
        .clone()
        .expect("preview is a stream with a current url");
    assert_eq!(sample.playlist.len(), 1, "short-queue fixture has one item");
    assert_eq!(sample.playlist[0], PlaylistItem::Url(url.clone()));
    assert!(sample.playlist[0].is_current(None, Some(url.as_str())));
    assert!(
        sample.chapters.is_empty(),
        "short-queue fixture has no chapters"
    );
    assert!(
        sample.chapters_view.bookmarks.is_empty(),
        "short-queue fixture has no bookmarks"
    );
    assert!(sample.chapters_view.current_index.is_none());
}

#[test]
fn side_panel_bookmarks_sample_keeps_bookmarks_in_the_first_viewport() {
    let sample = side_panel_bookmarks_sample();

    assert_eq!(sample.chapters.len(), 2);
    assert_eq!(sample.chapters_view.current_index, Some(1));
    assert_eq!(sample.chapters_view.bookmarks.len(), 3);
    assert!(sample.current_file.is_some());
}

#[test]
fn side_panel_empty_chapters_sample_supports_the_bookmark_affordance() {
    let sample = side_panel_empty_chapters_sample();

    assert!(sample.has_media);
    assert!(sample.current_file.is_some());
    assert!(sample.chapters.is_empty());
    assert!(sample.chapters_view.bookmarks.is_empty());
    assert_eq!(sample.playlist.len(), 1);
}

#[test]
fn lyrics_preview_sample_is_a_synced_sheet_with_a_mid_active_line() {
    let (document, position) = lyrics_preview_sample();

    assert!(
        document.has_timings,
        "preview fixture must be a synced sheet"
    );
    assert_eq!(document.lines.len(), 8);
    assert_eq!(document.title.as_deref(), Some("Neon Skyline"));
    assert_eq!(document.artist.as_deref(), Some("The Wander Club"));

    // The smoke screenshot relies on a mid-sheet line being the active (brightened) one, so the
    // fixture proves the surface has lines both above and below the highlight.
    let active =
        lrc::active_index(&document.lines, position).expect("preview position lands on a line");
    assert!(
        active > 0 && active + 1 < document.lines.len(),
        "active line should sit mid-sheet, got {active}",
    );
    assert_eq!(document.lines[active].text, "A neon skyline out of sight");
}

/// The surface renders the session's projection: the fixture goes through the same
/// `project_local` the coordinator uses for a real sidecar.
#[test]
fn lyrics_preview_views_project_through_the_session() {
    let synced = lyrics_preview_view(LyricsPreviewMode::Synced);
    assert_eq!(synced.state, LyricsState::Synced);
    assert_eq!(synced.header, "LYRICS");
    assert_eq!(synced.lines.len(), 8);
    let active = synced.active_index.expect("the fixture lands on a line");
    assert_eq!(synced.lines[active].text, "A neon skyline out of sight");
    assert!(synced.message.is_none());

    let plain = lyrics_preview_view(LyricsPreviewMode::Plain);
    assert_eq!(plain.state, LyricsState::Plain);
    assert_eq!(plain.header, "LYRICS · NOT SYNCED");
    assert_eq!(plain.active_index, None);

    let empty = lyrics_preview_view(LyricsPreviewMode::Empty);
    assert!(empty.lines.is_empty());
    assert!(empty.message.is_some(), "the empty state explains itself");
}

#[test]
fn lyrics_surface_gates_on_local_audio_only() {
    // The overlay reveals for a local audio file, and never for video, a stream, or no media — so
    // the video-first player stays untouched.
    let audio = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/music/song.flac")),
        ..PlayerState::default()
    }));
    assert_eq!(
        current_audio_path(&audio),
        Some(PathBuf::from("/music/song.flac"))
    );

    let video = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/films/movie.mkv")),
        ..PlayerState::default()
    }));
    assert!(current_audio_path(&video).is_none());

    let stream = Rc::new(RefCell::new(PlayerState {
        current_url: Some("https://example.com/live.mp3".to_owned()),
        ..PlayerState::default()
    }));
    assert!(current_audio_path(&stream).is_none());

    assert!(current_audio_path(&Rc::new(RefCell::new(PlayerState::default()))).is_none());
}

#[test]
fn a_fetched_sheet_names_where_it_came_from_and_local_or_status_views_do_not() {
    // The badge beside LYRICS says LRCLIB for a sheet the lookup fetched and CACHED for one an
    // earlier lookup stored, as macOS does; a sidecar sheet and every status view carry none.
    let view = |state, origin| LyricsLookupView {
        source: None,
        generation: 1,
        header: "LYRICS".to_owned(),
        state,
        origin,
        message: None,
        detail: None,
        lines: Vec::new(),
        active_index: None,
        stage: Vec::new(),
        practice: None,
        lookup_in_flight: false,
        can_lookup_online: false,
        private_session: false,
    };
    assert_eq!(
        lyrics_origin_badge(&view(
            LyricsLookupState::Synced,
            LyricsSourceKind::LrclibExact
        )),
        Some("LRCLIB")
    );
    assert_eq!(
        lyrics_origin_badge(&view(
            LyricsLookupState::Plain,
            LyricsSourceKind::LrclibSearch
        )),
        Some("LRCLIB")
    );
    assert_eq!(
        lyrics_origin_badge(&view(LyricsLookupState::Synced, LyricsSourceKind::Cache)),
        Some("CACHED")
    );
    assert_eq!(
        lyrics_origin_badge(&view(LyricsLookupState::Synced, LyricsSourceKind::Sidecar)),
        None
    );
    assert_eq!(
        lyrics_origin_badge(&view(LyricsLookupState::NotFound, LyricsSourceKind::None)),
        None
    );
    assert_eq!(
        lyrics_origin_badge(&view(
            LyricsLookupState::Loading,
            LyricsSourceKind::LrclibExact
        )),
        None
    );
}

#[test]
fn sidecar_lyrics_next_to_audio_parse_as_a_synced_sheet() {
    // A local audio file with a matching `.lrc` resolves to synchronized lyrics (the shell's
    // discover → parse expression, end to end on disk).
    let dir = unique_temp_dir("okp-gtk-lyrics-synced");
    let media = dir.path().join("Song.mp3");
    fs::write(&media, b"x").expect("media file");
    fs::write(
        dir.path().join("Song.lrc"),
        "[00:01.00]one\n[00:02.50]two\n",
    )
    .expect("sidecar");

    let document = okp_core::lyrics::read_sidecar(&media)
        .map(|text| lrc::parse(Some(&text)))
        .unwrap_or_default();

    assert!(document.has_timings);
    assert_eq!(document.lines.len(), 2);
    assert_eq!(document.lines[1].text, "two");
}

#[test]
fn missing_sidecar_resolves_to_an_empty_document_for_the_empty_state() {
    // A local audio file with no sidecar yields the calm empty state, never debug text: the
    // discover → parse expression produces the empty document `rebuild` renders as "No lyrics".
    let dir = unique_temp_dir("okp-gtk-lyrics-empty");
    let media = dir.path().join("Instrumental.flac");
    fs::write(&media, b"x").expect("media file");

    let document = okp_core::lyrics::read_sidecar(&media)
        .map(|text| lrc::parse(Some(&text)))
        .unwrap_or_default();

    assert!(document.is_empty());
    assert!(!document.has_timings);
}

#[test]
#[ignore = "needs a display server"]
fn audio_settings_edit_preserves_an_extension_written_after_the_page_opened() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(path.clone()),
            ..PlayerState::default()
        }));
        let row = settings_audio_normalization_row(state, Rc::new(StatusToast::new()));
        let switches = descendants_with_class(row.upcast_ref(), "okp-settings-switch");
        let toggle = switches[0].downcast_ref::<gtk::Button>().unwrap();
        assert!(!toggle.has_css_class("is-active"));

        fs::write(&path, r#"{"version":2,"extension":{"keep":true}}"#).unwrap();
        toggle.emit_clicked();

        assert!(toggle.has_css_class("is-active"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["audio"]["normalization"], true);
        assert_eq!(saved["extension"]["keep"], true);
    });
}

#[test]
fn audio_device_restore_skips_auto_or_blank_devices() {
    assert!(!should_restore_audio_device(""));
    assert!(!should_restore_audio_device("  "));
    assert!(!should_restore_audio_device("auto"));
    assert!(should_restore_audio_device("pulse/alsa_output"));
}

#[test]
fn audio_device_restore_retry_is_bounded() {
    let pending = PendingAudioDeviceRestore::new("pulse/device".to_owned());

    let pending = next_audio_device_restore_retry(pending, 3).expect("first miss should retry");
    assert_eq!(pending.attempts, 1);

    let pending = next_audio_device_restore_retry(pending, 3).expect("second miss should retry");
    assert_eq!(pending.attempts, 2);

    assert_eq!(next_audio_device_restore_retry(pending, 3), None);
}

#[test]
fn playlist_path_detects_m3u_variants() {
    assert!(is_playlist_path(Path::new("/tmp/list.m3u")));
    assert!(is_playlist_path(Path::new("/tmp/list.M3U8")));
    assert!(!is_playlist_path(Path::new("/tmp/movie.mkv")));
}

#[test]
fn launch_args_keep_ordered_media_urls_and_subtitles() {
    let launch = parse_launch_args_from(
        [
            "/media/b.mkv",
            "https://example.test/a.mp4",
            "/media/b.mkv",
            "/media/captions.srt",
            "--sub",
            "/media/forced.ass",
            "/media/readme.txt",
        ]
        .into_iter()
        .map(Into::into),
    );

    assert_eq!(
        launch.items,
        vec![
            local_item("/media/b.mkv"),
            url_item("https://example.test/a.mp4")
        ]
    );
    assert_eq!(
        launch.subtitles,
        vec![
            PathBuf::from("/media/captions.srt"),
            PathBuf::from("/media/forced.ass")
        ]
    );
    assert!(launch.playlists.is_empty());
    assert_eq!(launch.directives, LaunchDirectives::default());
}

#[test]
fn launch_args_parse_explicit_resume_and_track_hints_without_treating_ids_as_files() {
    let launch = parse_launch_args_from(
        [
            "--resume=1:30",
            "/media/movie.mkv",
            "--sub",
            "3",
            "--audio=2",
        ]
        .into_iter()
        .map(Into::into),
    );

    assert_eq!(launch.items, vec![local_item("/media/movie.mkv")]);
    assert_eq!(
        launch.directives,
        LaunchDirectives {
            resume_seconds: Some(90.0),
            subtitle: Some(launch_args::TrackSelection::Id(3)),
            audio: Some(launch_args::TrackSelection::Id(2)),
        }
    );
    assert!(launch.subtitles.is_empty());
}

#[test]
fn launch_subtitle_file_flag_remains_compatible_with_track_hint_parser() {
    let launch = parse_launch_args_from(
        ["/media/movie.mkv", "--sub", "/media/forced.ass"]
            .into_iter()
            .map(Into::into),
    );

    assert_eq!(launch.items, vec![local_item("/media/movie.mkv")]);
    assert_eq!(launch.subtitles, vec![PathBuf::from("/media/forced.ass")]);
    assert_eq!(launch.directives.subtitle, None);
}

#[test]
fn launch_args_decode_file_uris_and_detect_playlists() {
    let launch = parse_launch_args_from(
        [
            "file:///tmp/OK%20Player/movie.mkv",
            "file:///tmp/OK%20Player/list.m3u8",
            "file:///tmp/OK%20Player/subs.vtt",
        ]
        .into_iter()
        .map(Into::into),
    );

    assert_eq!(launch.items, vec![local_item("/tmp/OK Player/movie.mkv")]);
    assert_eq!(
        launch.playlists,
        vec![PathBuf::from("/tmp/OK Player/list.m3u8")]
    );
    assert_eq!(
        launch.subtitles,
        vec![PathBuf::from("/tmp/OK Player/subs.vtt")]
    );
}

#[test]
fn launch_args_resolve_relative_paths_against_command_line_cwd() {
    let launch = parse_launch_args_from_cwd(
        ["movie.mkv", "--sub", "subs.srt"]
            .into_iter()
            .map(Into::into),
        Some(Path::new("/tmp/OK Player")),
    );

    assert_eq!(launch.items, vec![local_item("/tmp/OK Player/movie.mkv")]);
    assert_eq!(
        launch.subtitles,
        vec![PathBuf::from("/tmp/OK Player/subs.srt")]
    );
}

#[test]
fn load_launch_args_uses_explicit_playlist_for_multiple_items() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let launch = LaunchArgs {
        items: vec![
            local_item("/media/a.mkv"),
            url_item("https://example.test/b.mp4"),
        ],
        playlists: Vec::new(),
        subtitles: Vec::new(),
        directives: LaunchDirectives::default(),
        explicit: true,
    };

    assert!(load_launch_args(&state, &launch));

    let state = state.borrow();
    assert_eq!(state.current_file, Some(PathBuf::from("/media/a.mkv")));
    assert_eq!(state.current_url, None);
    assert_eq!(state.playlist.list().items(), launch.items.as_slice());
}

fn forwarded_launch(path: &Path) -> LaunchRequest {
    LaunchRequest::Args(LaunchArgs {
        items: vec![PlaylistItem::Local(path.to_path_buf())],
        ..LaunchArgs::default()
    })
}

fn launch_delivery_without_startup_media() -> LaunchDeliveryGate {
    Rc::new(RefCell::new(launch_args::LaunchDelivery::with_startup(
        LaunchRequest::Args(LaunchArgs::default()),
    )))
}

#[test]
fn forwarded_launches_wait_for_the_player_and_apply_in_arrival_order() {
    let root = tempfile::tempdir().expect("test folder should be created");
    let first = root.path().join("First.mkv");
    let second = root.path().join("Second.mkv");
    let during_playback = root.path().join("Third.mkv");
    for path in [&first, &second, &during_playback] {
        fs::write(path, []).expect("test media should be written");
    }
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    }));
    // A cold start without media whose window maps before its engine exists.
    let delivery = launch_delivery_without_startup_media();
    mark_startup_window_mapped(&delivery, &state);

    deliver_launch_request(&delivery, &state, forwarded_launch(&first));
    deliver_launch_request(&delivery, &state, forwarded_launch(&second));
    {
        let state = state.borrow();
        assert_eq!(
            state.current_file, None,
            "a forwarded launch must not be recorded as loaded before the player exists"
        );
        assert_eq!(state.source_generation, 0);
    }

    state.borrow_mut().mpv =
        Some(Mpv::new().expect("libmpv is required by the existing GTK suite"));
    mark_startup_player_ready(&delivery, &state);
    {
        let state = state.borrow();
        assert_eq!(
            state.source_generation, 2,
            "both held launches are applied once the player is ready"
        );
        assert_eq!(
            state.current_file.as_deref(),
            Some(second.as_path()),
            "the later launch is applied after the earlier one"
        );
    }

    deliver_launch_request(&delivery, &state, forwarded_launch(&during_playback));
    let state = state.borrow();
    assert_eq!(state.source_generation, 3);
    assert_eq!(
        state.current_file.as_deref(),
        Some(during_playback.as_path()),
        "a launch while playing still replaces the current file at once"
    );
}

#[test]
fn forwarded_launch_after_the_engine_is_detached_waits_for_an_engine() {
    let root = tempfile::tempdir().expect("test folder should be created");
    let clip = root.path().join("Clip.mkv");
    fs::write(&clip, []).expect("test media should be written");
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        mpv: Some(Mpv::new().expect("libmpv is required by the existing GTK suite")),
        ..PlayerState::default()
    }));
    let delivery = launch_delivery_without_startup_media();
    mark_startup_player_ready(&delivery, &state);
    mark_startup_window_mapped(&delivery, &state);

    // Closing the window detaches the engine before the process quits.
    let engine = state.borrow_mut().mpv.take();
    deliver_launch_request(&delivery, &state, forwarded_launch(&clip));
    assert_eq!(
        state.borrow().current_file,
        None,
        "a launch with no engine to play it must not be recorded as loaded"
    );

    state.borrow_mut().mpv = engine;
    mark_startup_player_ready(&delivery, &state);
    assert_eq!(state.borrow().current_file.as_deref(), Some(clip.as_path()));
}

/// Media files in a fresh folder, and a ready, idle player with a real engine whose launch queue
/// has already applied an empty cold start.
fn idle_player_with_launch_queue(
    names: &[&str],
) -> (
    tempfile::TempDir,
    Vec<PathBuf>,
    Rc<RefCell<PlayerState>>,
    LaunchDeliveryGate,
) {
    let root = tempfile::tempdir().expect("test folder should be created");
    let paths: Vec<PathBuf> = names.iter().map(|name| root.path().join(name)).collect();
    for path in &paths {
        fs::write(path, []).expect("test media should be written");
    }
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        mpv: Some(Mpv::new().expect("libmpv is required by the existing GTK suite")),
        ..PlayerState::default()
    }));
    let delivery = launch_delivery_without_startup_media();
    mark_startup_player_ready(&delivery, &state);
    mark_startup_window_mapped(&delivery, &state);
    (root, paths, state, delivery)
}

/// Stands in for a launch request kind that is applied asynchronously: its handler keeps the
/// released request instead of applying it, so it stays in flight until the test completes it.
fn hold_launch_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    request: LaunchRequest,
    deadline: Duration,
) -> ReleasedLaunchRequest {
    let released = delivery.borrow_mut().push(request);
    let mut held = None;
    drive_released_launch_requests(delivery, state, released, deadline, |_, _, released| {
        held = Some(released);
        LaunchApply::Pending
    });
    held.expect("an idle, ready player takes the request at once")
}

/// What an asynchronous completion does: apply the request only while the queue still holds it in
/// flight, then report it.
fn complete_held_launch_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    held: ReleasedLaunchRequest,
) {
    let launch_args::ReleasedLaunch { ticket, request } = held;
    if delivery.borrow().is_in_flight(ticket) {
        let LaunchRequest::Args(launch_args) = request else {
            panic!("the held request is a command line");
        };
        apply_launch_args(state, &launch_args);
    }
    finish_launch_request(delivery, state, ticket);
}

fn run_main_context_until(context: &glib::MainContext, mut done: impl FnMut() -> bool) {
    let give_up = Instant::now() + Duration::from_secs(2);
    while !done() && Instant::now() < give_up {
        context.iteration(false);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_launch_applied_later_holds_the_next_launch_until_it_completes() {
    let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let context = glib::MainContext::default();
    let _context_guard = context.acquire().unwrap();
    let (_root, paths, state, delivery) = idle_player_with_launch_queue(&["A.mkv", "B.mkv"]);
    let [first, second] = paths.as_slice() else {
        unreachable!()
    };
    let deadline = Duration::from_millis(20);

    // `open A` is still being applied off the UI thread when `add B` arrives.
    let held = hold_launch_request(&delivery, &state, forwarded_launch(first), deadline);
    deliver_launch_request(&delivery, &state, forwarded_launch(second));
    assert_eq!(
        state.borrow().current_file,
        None,
        "a launch must wait while the one before it is still being applied"
    );

    complete_held_launch_request(&delivery, &state, held);
    {
        let state = state.borrow();
        assert_eq!(state.source_generation, 2, "A is applied, then B");
        assert_eq!(state.current_file.as_deref(), Some(second.as_path()));
    }

    // A's deadline passing after A was reported changes nothing.
    let after_deadline = Instant::now() + deadline * 3;
    run_main_context_until(&context, || Instant::now() >= after_deadline);
    assert_eq!(state.borrow().source_generation, 2);
}

#[test]
fn completing_a_launch_removes_its_main_context_deadline() {
    let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK.lock().unwrap();
    let context = glib::MainContext::default();
    let _context_guard = context.acquire().unwrap();
    let (_root, paths, state, delivery) = idle_player_with_launch_queue(&["A.mkv"]);
    let held = hold_launch_request(
        &delivery,
        &state,
        forwarded_launch(&paths[0]),
        Duration::from_secs(60),
    );
    let deadline = context
        .find_source_by_id(state.borrow().launch_deadline.as_ref().unwrap())
        .expect("a pending launch has an attached deadline");

    complete_held_launch_request(&delivery, &state, held);

    assert!(delivery.borrow().is_idle());
    assert!(
        deadline.is_destroyed(),
        "a completed launch must leave no thread-local callback on the main context"
    );
}

#[test]
fn a_launch_whose_completion_never_arrives_is_given_up_after_the_deadline() {
    let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let context = glib::MainContext::default();
    let _context_guard = context.acquire().unwrap();
    let (_root, paths, state, delivery) =
        idle_player_with_launch_queue(&["A.mkv", "B.mkv", "C.mkv", "D.mkv"]);
    let [first, second, third, fourth] = paths.as_slice() else {
        unreachable!()
    };
    let deadline = Duration::from_millis(20);

    let lost = hold_launch_request(&delivery, &state, forwarded_launch(first), deadline);
    deliver_launch_request(&delivery, &state, forwarded_launch(second));
    assert_eq!(state.borrow().current_file, None);

    run_main_context_until(&context, || state.borrow().current_file.is_some());
    {
        let state = state.borrow();
        assert_eq!(
            state.current_file.as_deref(),
            Some(second.as_path()),
            "the next launch is applied once the queue gives up on the one before it"
        );
        assert_eq!(state.source_generation, 1);
    }

    // C is being applied with D waiting behind it when A's completion finally turns up. It must
    // neither apply A over B nor release D before C has been applied.
    let held = hold_launch_request(&delivery, &state, forwarded_launch(third), deadline);
    deliver_launch_request(&delivery, &state, forwarded_launch(fourth));
    complete_held_launch_request(&delivery, &state, lost);
    {
        let state = state.borrow();
        assert_eq!(state.current_file.as_deref(), Some(second.as_path()));
        assert_eq!(state.source_generation, 1);
    }

    complete_held_launch_request(&delivery, &state, held);
    {
        let state = state.borrow();
        assert_eq!(state.current_file.as_deref(), Some(fourth.as_path()));
        assert_eq!(state.source_generation, 3, "B, then C, then D");
    }

    let after_deadline = Instant::now() + deadline * 3;
    run_main_context_until(&context, || Instant::now() >= after_deadline);
    assert_eq!(state.borrow().source_generation, 3);
}

#[test]
fn explicit_launch_resume_overrides_remembered_position_for_one_open_only() {
    let path = PathBuf::from("/media/resume-precedence.mkv");
    let state = Rc::new(RefCell::new(PlayerState::default()));
    state.borrow_mut().history.record_source_with_title(
        &PlaylistItem::Local(path.clone()),
        240.0,
        600.0,
        false,
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
    );

    state.borrow_mut().next_launch_directives = Some(LaunchDirectives {
        resume_seconds: Some(90.0),
        ..LaunchDirectives::default()
    });
    remember_loaded_media_source(&state, path.clone());
    let explicit = state.borrow().pending_resume.expect("explicit resume");
    assert_eq!(
        explicit.target.origin,
        launch_args::ResumeOrigin::ExplicitLaunch
    );
    assert_eq!(explicit.target.seconds, 90.0);

    // A later ordinary open has no leftover launch directive and resolves the unchanged history.
    remember_loaded_media_source(&state, path.clone());
    let remembered = state.borrow().pending_resume.expect("remembered resume");
    assert_eq!(
        remembered.target.origin,
        launch_args::ResumeOrigin::Remembered
    );
    assert_eq!(remembered.target.seconds, 240.0);
}

#[test]
fn reopening_a_url_restores_eligible_progress_and_preferences_by_original_identity() {
    let url = "https://example.com/watch?v=stable-id&token=required%2Fvalue";
    let source = PlaylistItem::Url(url.to_owned());
    let state = Rc::new(RefCell::new(PlayerState::default()));
    {
        let mut state = state.borrow_mut();
        state.history.record_source_with_title(
            &source,
            180.0,
            600.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Set("Saved title".to_owned()),
        );
        state.history.record_source_preferences(
            &source,
            history::PlaybackPreferences {
                speed: Some(1.25),
                ..history::PlaybackPreferences::default()
            },
            false,
        );
    }

    remember_loaded_url_source(&state, url.to_owned());
    assert!(
        state.borrow().pending_preferences.is_none(),
        "remembered choices wait for the media to load"
    );
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);

    let state = state.borrow();
    let resume = state.pending_resume.expect("remembered URL resume");
    assert_eq!(resume.target.origin, launch_args::ResumeOrigin::Remembered);
    assert_eq!(resume.target.seconds, 180.0);
    assert_eq!(
        state.pending_preferences,
        Some((
            source,
            history::PlaybackPreferences {
                speed: Some(1.25),
                ..history::PlaybackPreferences::default()
            }
        ))
    );
}

#[test]
fn unique_media_paths_keeps_order_and_skips_non_media_duplicates() {
    let paths = vec![
        PathBuf::from("/media/a.mkv"),
        PathBuf::from("/media/a.mkv"),
        PathBuf::from("/media/subs.srt"),
        PathBuf::from("/media/b.flac"),
        PathBuf::from("/media/readme.txt"),
    ];

    assert_eq!(
        unique_media_paths(paths),
        vec![
            PathBuf::from("/media/a.mkv"),
            PathBuf::from("/media/b.flac")
        ]
    );
}

#[test]
fn selected_media_paths_keep_selection_order_and_skip_non_media() {
    let paths = vec![
        PathBuf::from("/media/b.mkv"),
        PathBuf::from("/media/subs.srt"),
        PathBuf::from("/media/a.mp4"),
        PathBuf::from("/media/b.mkv"),
        PathBuf::from("/media/list.m3u"),
    ];

    assert_eq!(
        selected_media_paths(&paths),
        vec![PathBuf::from("/media/b.mkv"), PathBuf::from("/media/a.mp4")]
    );
}

#[test]
fn selected_subtitle_paths_keep_order_and_deduplicate() {
    let paths = vec![
        PathBuf::from("/media/a.en.srt"),
        PathBuf::from("/media/movie.mkv"),
        PathBuf::from("/media/a.en.srt"),
        PathBuf::from("/media/a.signs.ass"),
    ];

    assert_eq!(
        selected_subtitle_paths(&paths),
        vec![
            PathBuf::from("/media/a.en.srt"),
            PathBuf::from("/media/a.signs.ass")
        ]
    );
}

#[test]
fn selected_playlist_path_picks_first_m3u_variant() {
    let paths = vec![
        PathBuf::from("/media/movie.mkv"),
        PathBuf::from("/media/queue.m3u8"),
        PathBuf::from("/media/other.m3u"),
    ];

    assert_eq!(
        selected_playlist_path(&paths),
        Some(PathBuf::from("/media/queue.m3u8"))
    );
}

#[test]
fn native_file_dialog_result_preserves_selected_local_path_order() {
    let files = gtk::gio::ListStore::new::<gtk::gio::File>();
    files.append(&gtk::gio::File::for_path("/media/Episode 2.mkv"));
    files.append(&gtk::gio::File::for_path("/media/Episode 10.mkv"));

    assert_eq!(
        native_file_dialog_paths(Ok(files.upcast())),
        NativeFileDialogResult::Selected(vec![
            PathBuf::from("/media/Episode 2.mkv"),
            PathBuf::from("/media/Episode 10.mkv"),
        ])
    );
}

#[test]
fn native_file_dialog_result_rejects_empty_or_non_local_selections() {
    let empty = gtk::gio::ListStore::new::<gtk::gio::File>();
    assert!(matches!(
        native_file_dialog_paths(Ok(empty.upcast())),
        NativeFileDialogResult::Failed(error) if error.contains("empty selection")
    ));

    let remote = gtk::gio::ListStore::new::<gtk::gio::File>();
    remote.append(&gtk::gio::File::for_uri("https://example.com/movie.mkv"));
    assert!(matches!(
        native_file_dialog_paths(Ok(remote.upcast())),
        NativeFileDialogResult::Failed(error) if error.contains("local filesystem path")
    ));
}

#[test]
fn native_file_dialog_result_treats_cancel_and_dismiss_as_no_op() {
    for error in [
        glib::Error::new(gtk::DialogError::Cancelled, "cancelled"),
        glib::Error::new(gtk::DialogError::Dismissed, "dismissed"),
        glib::Error::new(gtk::gio::IOErrorEnum::Cancelled, "cancelled"),
    ] {
        assert_eq!(
            native_file_dialog_paths(Err(error)),
            NativeFileDialogResult::Cancelled
        );
    }
}

#[test]
fn native_file_dialog_result_keeps_failures_visible_to_the_caller() {
    let result = native_file_dialog_paths(Err(glib::Error::new(
        gtk::DialogError::Failed,
        "portal unavailable",
    )));

    assert!(matches!(
        result,
        NativeFileDialogResult::Failed(error) if error.contains("portal unavailable")
    ));
}

#[test]
fn selected_media_paths_expands_folders_in_natural_order() {
    let root = unique_temp_dir("okp-folder-selection");
    let first = root.path().join("Episode 1.mp4");
    let second = root.path().join("Episode 2.mkv");
    let tenth = root.path().join("Episode 10.mkv");
    fs::write(&tenth, []).expect("test media should be created");
    fs::write(&first, []).expect("test media should be created");
    fs::write(root.path().join("Episode 2.srt"), []).expect("test subtitle should be created");
    fs::write(&second, []).expect("test media should be created");
    fs::write(root.path().join("cover.jpg"), []).expect("test ignored file should be created");

    assert_eq!(
        selected_media_paths(&[root.path().to_owned()]),
        vec![first, second, tenth]
    );

    root.close().expect("test folder should be removed");
}

#[test]
fn selected_media_paths_expands_multiple_folders_in_selection_order() {
    let root = unique_temp_dir("okp-folder-multi-selection");
    let season_one = root.path().join("Season 1");
    let season_two = root.path().join("Season 2");
    fs::create_dir_all(&season_one).expect("first test folder should be created");
    fs::create_dir_all(&season_two).expect("second test folder should be created");
    let s1e1 = season_one.join("Episode 1.mkv");
    let s1e2 = season_one.join("Episode 2.mkv");
    let s2e1 = season_two.join("Episode 1.mkv");
    let s2e10 = season_two.join("Episode 10.mkv");
    fs::write(&s1e2, []).expect("test media should be created");
    fs::write(&s1e1, []).expect("test media should be created");
    fs::write(&s2e10, []).expect("test media should be created");
    fs::write(&s2e1, []).expect("test media should be created");

    assert_eq!(
        selected_media_paths(&[season_two, season_one]),
        vec![s2e1, s2e10, s1e1, s1e2]
    );

    root.close().expect("test folders should be removed");
}

#[test]
fn load_selected_local_paths_uses_explicit_playlist_for_multiple_media() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let paths = vec![
        PathBuf::from("/media/b.mkv"),
        PathBuf::from("/media/subs.srt"),
        PathBuf::from("/media/a.mp4"),
        PathBuf::from("/media/b.mkv"),
    ];

    assert!(load_selected_local_paths(&state, paths));

    let state = state.borrow();
    assert_eq!(state.current_file, Some(PathBuf::from("/media/b.mkv")));
    assert_eq!(
        state.playlist.list().items(),
        [local_item("/media/b.mkv"), local_item("/media/a.mp4")]
    );
}

#[test]
fn load_selected_local_paths_preserves_folder_playlist_for_single_media() {
    let root = unique_temp_dir("okp-selection");
    let first = root.path().join("Episode 1.mkv");
    let second = root.path().join("Episode 2.mkv");
    let subtitle = root.path().join("Episode 2.srt");
    fs::write(&first, []).expect("test media should be created");
    fs::write(&second, []).expect("test media should be created");
    fs::write(&subtitle, []).expect("test subtitle should be created");

    let state = Rc::new(RefCell::new(PlayerState::default()));

    assert!(load_selected_local_paths(&state, vec![second.clone()]));
    settle_playlist(&state);

    let state_ref = state.borrow();
    assert_eq!(state_ref.current_file, Some(second.clone()));
    assert_eq!(
        state_ref.playlist.list().items(),
        [
            PlaylistItem::Local(first.clone()),
            PlaylistItem::Local(second.clone())
        ]
    );
    drop(state_ref);

    root.close().expect("test folder should be removed");
}

#[test]
fn load_selected_local_paths_opens_folder_as_playlist() {
    let root = unique_temp_dir("okp-folder-load");
    let first = root.path().join("Episode 1.mkv");
    let second = root.path().join("Episode 2.mkv");
    fs::write(&second, []).expect("test media should be created");
    fs::write(&first, []).expect("test media should be created");

    let state = Rc::new(RefCell::new(PlayerState::default()));

    assert!(load_selected_local_paths(
        &state,
        vec![root.path().to_owned()]
    ));
    assert_eq!(settle_playlist(&state), None);

    let state_ref = state.borrow();
    assert_eq!(state_ref.current_file, Some(first.clone()));
    assert_eq!(
        state_ref.playlist.list().items(),
        [
            PlaylistItem::Local(first.clone()),
            PlaylistItem::Local(second.clone())
        ]
    );
    drop(state_ref);

    root.close().expect("test folder should be removed");
}

#[test]
fn playlist_drop_target_index_maps_before_after_slots() {
    assert_eq!(Playlist::drop_target_index(0, 2, false), Some(1));
    assert_eq!(Playlist::drop_target_index(0, 2, true), Some(2));
    assert_eq!(Playlist::drop_target_index(3, 1, false), Some(1));
    assert_eq!(Playlist::drop_target_index(3, 1, true), Some(2));
}

#[test]
fn playlist_drop_target_index_rejects_self_or_existing_slot() {
    assert_eq!(Playlist::drop_target_index(2, 2, false), None);
    assert_eq!(Playlist::drop_target_index(2, 2, true), None);
    assert_eq!(Playlist::drop_target_index(1, 2, false), None);
    assert_eq!(Playlist::drop_target_index(2, 1, true), None);
}

/// A `.deb` on a machine that subscribes to the OK Player archive. Since #725 that is
/// something the shell establishes by running `apt-cache policy` rather than something the
/// install kind implies, so a test about a subscribed machine has to say it is one — the
/// unsubscribed machine is a different capability with a different surface.
fn subscribed_deb_session() -> LinuxUpdateSession {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::Deb);
    session
        .lifecycle
        .package_source_observed(PackageSourceEvidence::Source {
            suite: "stable".to_owned(),
            deliverable: Some("0.12.0".to_owned()),
        });
    session
}

/// The `.deb` lane is system-managed end to end: the check still discovers a
/// release, but nothing in the app installs it and the surface says who does.
#[test]
fn a_deb_install_announces_the_package_manager_and_offers_no_in_app_install() {
    let mut session = subscribed_deb_session();
    session
        .lifecycle
        .start_check()
        .expect("a deb install still checks its feed");
    session
        .lifecycle
        .check_found("0.12.0")
        .expect("the feed found a newer release");

    let presentation = session.describe();
    assert_eq!(presentation.capability, UpdateCapability::SystemManaged);
    // The one action it has, and the reason it has one: what stood here was a button into
    // the desktop's system-wide updater, and removing that without this would leave the
    // announcement with nothing under it (#759).
    assert_eq!(
        primary_update_action(&presentation),
        Some(UpdateAction::CopyUpgradeCommand),
        "a system-managed install offers the command for its own package"
    );
    assert!(
        !UpdateAction::CopyUpgradeCommand.applies_update_in_app(),
        "and that command is not an in-app install: apt runs it, not OK Player"
    );
    assert!(presentation.updates_message.contains("0.12.0"));
    // The tool by the name the user knows it by, and the suite it will fetch from. Naming the
    // suite is what makes the sentence answerable: a machine told "apt has it" and then told
    // by its own updater that there is nothing can at least see which channel it is on (#725).
    assert!(
        presentation.updates_message.contains("apt"),
        "unexpected message: {}",
        presentation.updates_message
    );
    assert!(
        presentation.updates_message.contains("stable"),
        "the message should name the suite that carries it: {}",
        presentation.updates_message
    );
    assert!(!presentation.action_closes_the_app);
    assert!(session.offer_surface_visible());

    // Every step that would install something in-app is refused by the model,
    // so no shell path can reach one.
    assert!(session.lifecycle.start_download().is_err());
    assert!(session.lifecycle.start_apply().is_err());
    assert!(session.lifecycle.retry_failed_update().is_err());

    // And the surface can point at the repository apt actually installs from.
    assert_eq!(
        system_repository_hint(InstallKind::Deb),
        Some(APT_REPOSITORY_URL)
    );
}

/// A skipped system-managed offer keeps telling the user how to get it; it
/// just stops occupying the player surface.
#[test]
fn a_skipped_deb_offer_keeps_its_instructions_but_leaves_the_player_surface() {
    let mut session = subscribed_deb_session();
    session.lifecycle.start_check().expect("check starts");
    session.lifecycle.check_found("0.12.0").expect("found");
    session.lifecycle.skip_offer().expect("offer is skippable");

    let presentation = session.describe();
    assert!(!session.offer_surface_visible());
    // Silenced, not made unreachable: the command that installs it stays on the Settings
    // surface for the user who changes their mind (#759).
    assert_eq!(
        primary_update_action(&presentation),
        Some(UpdateAction::CopyUpgradeCommand)
    );
    assert!(presentation.updates_message.contains("apt"));
}

/// The AppImage lane self-applies, and a successful apply lands in
/// "installed — restart to switch" rather than claiming the new version is
/// running (#660).
#[test]
fn an_appimage_apply_ends_in_a_pending_restart_that_never_claims_the_new_version() {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    session.lifecycle.start_check().expect("check starts");
    session.lifecycle.check_found("0.12.0").expect("found");

    let offered = session.describe();
    assert_eq!(
        primary_update_action(&offered),
        Some(UpdateAction::DownloadUpdate)
    );
    assert!(
        offered.action_closes_the_app,
        "accepting the AppImage offer closes the player, and the surface must be able to warn"
    );

    session.lifecycle.start_download().expect("download starts");
    session
        .lifecycle
        .download_and_apply_needs_restart()
        .expect("the one-call lane lands on a pending restart");

    let pending = session.describe();
    assert_eq!(pending.version_in_use, APP_BUILD_VERSION);
    assert_eq!(
        pending.claim,
        VersionClaim::Superseded {
            newer: "0.12.0".to_owned()
        }
    );
    assert_eq!(
        primary_update_action(&pending),
        Some(UpdateAction::RestartToFinish)
    );
    assert!(pending.updates_message.contains("Restart"));
    assert!(
        pending.about_message.contains(APP_BUILD_VERSION),
        "About must keep reporting the running build: {}",
        pending.about_message
    );
    assert!(session.offer_surface_visible());
}

/// A retry resumes where the failure happened: a payload still on disk is
/// applied, a download that never landed starts over, and a check that failed
/// before it found anything is simply checked again.
#[test]
fn a_retry_resumes_the_step_that_failed() {
    let mut staged = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    staged.lifecycle.start_check().expect("check starts");
    staged.lifecycle.check_found("0.12.0").expect("found");
    staged.lifecycle.start_download().expect("download starts");
    staged
        .lifecycle
        .download_and_apply_failed("the updater could not be launched")
        .expect("the lane reports its own failure");
    staged
        .lifecycle
        .retry_failed_update()
        .expect("a staged failure is retryable");
    assert!(matches!(
        staged.lifecycle.state(),
        UpdateState::ReadyToApply { .. }
    ));

    let mut unstaged = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    unstaged.lifecycle.start_check().expect("check starts");
    unstaged.lifecycle.check_found("0.12.0").expect("found");
    unstaged
        .lifecycle
        .start_download()
        .expect("download starts");
    unstaged
        .lifecycle
        .download_failed("the connection dropped")
        .expect("a download can fail");
    unstaged
        .lifecycle
        .retry_failed_update()
        .expect("an unstaged failure is retryable");
    assert!(matches!(
        unstaged.lifecycle.state(),
        UpdateState::Available { .. }
    ));

    // A check that failed before discovery has no target, so there is nothing
    // to resume; the surface still offers Retry, and checking again is what it
    // has to repeat.
    let mut nothing_found = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    nothing_found.lifecycle.start_check().expect("check starts");
    nothing_found
        .lifecycle
        .check_failed("the feed is unreachable")
        .expect("a check can fail");
    assert_eq!(
        primary_update_action(&nothing_found.describe()),
        Some(UpdateAction::Retry)
    );
    assert!(nothing_found.lifecycle.retry_failed_update().is_err());
    assert!(nothing_found.lifecycle.start_check().is_ok());
}

/// Which half of the one-call step failed decides what a retry repeats: a
/// download that never landed is fetched again, and only a payload that is
/// really on disk is re-applied.
#[test]
fn a_dropped_download_is_not_recorded_as_a_staged_payload() {
    fn downloading(version: &str) -> Rc<RefCell<PlayerState>> {
        let mut session = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
        session.lifecycle.start_check().expect("check starts");
        session.lifecycle.check_found(version).expect("found");
        session.lifecycle.start_download().expect("download starts");
        Rc::new(RefCell::new(PlayerState {
            linux_update: session,
            ..PlayerState::default()
        }))
    }

    let dropped = downloading("0.12.0");
    report_download_lane_failure(
        &dropped,
        &UpdateStepFailure {
            reason: "the connection dropped".to_owned(),
            staged: false,
        },
    );
    assert!(matches!(
        dropped.borrow().linux_update.lifecycle.state(),
        UpdateState::Failed { staged: false, .. }
    ));
    dropped
        .borrow_mut()
        .linux_update
        .lifecycle
        .retry_failed_update()
        .expect("a dropped download is retryable");
    assert!(
        matches!(
            dropped.borrow().linux_update.lifecycle.state(),
            UpdateState::Available { .. }
        ),
        "a download that never landed must be fetched again, not applied"
    );

    let handed_off = downloading("0.12.0");
    report_download_lane_failure(
        &handed_off,
        &UpdateStepFailure {
            reason: "the updater could not be launched".to_owned(),
            staged: true,
        },
    );
    handed_off
        .borrow_mut()
        .linux_update
        .lifecycle
        .retry_failed_update()
        .expect("a staged failure is retryable");
    assert!(
        matches!(
            handed_off.borrow().linux_update.lifecycle.state(),
            UpdateState::ReadyToApply { .. }
        ),
        "a payload that is still on disk must be re-applied, not re-downloaded"
    );
}

/// The process that came back from a failed restart has no payload left — it
/// died with the previous process — so its recovery is a fresh check, and the
/// button the offer banner shows is that check rather than a retry that would
/// have to become one behind the user's back (#701).
#[test]
fn a_failed_restart_recovers_by_re_checking_and_the_button_says_so() {
    let session = LinuxUpdateSession::resumed(InstallKind::AppImage, Some("99.0.0".to_owned()));
    let state = Rc::new(RefCell::new(PlayerState {
        linux_update: session,
        ..PlayerState::default()
    }));
    assert!(matches!(
        state.borrow().linux_update.lifecycle.state(),
        UpdateState::Failed { staged: false, .. }
    ));
    assert!(update_needs_rediscovery(&state));

    let presentation = state.borrow().linux_update.describe();
    // The banner carries no check control of its own, so it shows this one.
    assert_eq!(
        offer_primary_update_action(&presentation),
        Some(UpdateAction::CheckNow),
        "the recovery is a check, and the offer surface offers it"
    );
    assert_eq!(
        presentation.action.map(UpdateAction::label),
        Some("Check for updates")
    );
    // Nothing here can be retried in place: the payload is gone.
    assert!(
        state
            .borrow_mut()
            .linux_update
            .lifecycle
            .retry_failed_update()
            .is_err(),
        "the model refuses an in-place retry that has nothing to repeat"
    );
    // And a screen reader hears the same thing the button says, rather than an
    // update it is not about to perform.
    assert_eq!(
        primary_action_accessible_label(UpdateAction::CheckNow),
        "Check for OK Player updates"
    );
    assert_ne!(
        primary_action_accessible_label(UpdateAction::CheckNow),
        primary_action_accessible_label(UpdateAction::DownloadUpdate),
        "a button that only starts a check must not be announced as an update"
    );
    assert_eq!(
        primary_action_accessible_label(UpdateAction::InstallAnyway),
        "Install the skipped update anyway"
    );
    assert!(
        state
            .borrow_mut()
            .linux_update
            .lifecycle
            .start_check()
            .is_ok(),
        "re-discovery is the recovery, and the standing offer allows a check"
    );
}

/// Skip a failed restart, then "Install anyway" on the resumed process: the
/// download it enters holds no payload, so the shell must re-discover (a check
/// has to be allowed again) rather than report the payload missing (#722).
#[test]
fn install_anyway_on_a_resumed_process_re_discovers_instead_of_failing() {
    let session = LinuxUpdateSession::resumed(InstallKind::AppImage, Some("99.0.0".to_owned()));
    let state = Rc::new(RefCell::new(PlayerState {
        linux_update: session,
        ..PlayerState::default()
    }));
    state
        .borrow_mut()
        .linux_update
        .lifecycle
        .skip_offer()
        .expect("the failed restart can be skipped");
    let restored = state
        .borrow_mut()
        .linux_update
        .lifecycle
        .install_anyway()
        .expect("install anyway is accepted")
        .clone();
    assert!(continues_without_the_user(&restored));

    assert!(settle_for_rediscovery(&state), "no payload: re-discover");
    assert!(
        state
            .borrow_mut()
            .linux_update
            .lifecycle
            .start_check()
            .is_ok(),
        "a check must be possible, not a dead-end Downloading state"
    );
}

/// A press does exactly what the projection said it would. The shell drives on
/// only a step already in flight; a state that offers the user its own control
/// is left for the user to take. So "Install anyway" over a payload the skip
/// kept stops at "Install and restart" — the action that does announce the
/// restart — instead of applying and relaunching behind a press the projection
/// says closes nothing (#696).
#[test]
fn the_shell_never_continues_past_an_action_the_user_has_to_take() {
    let mut staged = UpdateLifecycle::new(InstallKind::AppImage, "1.0.0");
    staged.start_check().expect("check starts");
    staged.check_found("0.12.0").expect("found");
    staged.start_download().expect("download starts");
    staged.download_finished().expect("payload verified");
    staged.start_apply().expect("apply starts");
    staged
        .apply_failed("permission denied")
        .expect("the apply failed over a landed payload");
    staged.skip_offer().expect("the offer can be skipped");

    let presentation = staged.describe();
    assert_eq!(presentation.action, Some(UpdateAction::InstallAnyway));
    assert!(
        !presentation.action_closes_the_app,
        "the projection promised this press closes nothing"
    );
    let restored = staged
        .install_anyway()
        .expect("a skipped staged payload can still be installed")
        .clone();
    assert!(
        !continues_without_the_user(&restored),
        "so the shell must not apply and relaunch behind it, got {restored:?}"
    );
    let next = staged.describe();
    assert_eq!(next.action, Some(UpdateAction::ApplyAndRestart));
    assert!(
        next.action_closes_the_app,
        "the press that ends the session is the user's next one"
    );

    // A retry restores an offer and stops there too: the download is a press.
    let mut retried = UpdateLifecycle::new(InstallKind::AppImage, "1.0.0");
    retried.start_check().expect("check starts");
    retried.check_found("0.12.0").expect("found");
    retried.start_download().expect("download starts");
    retried
        .download_failed("checksum mismatch")
        .expect("the download failed");
    let restored = retried
        .retry_failed_update()
        .expect("a discovered offer stays retryable")
        .clone();
    assert!(!continues_without_the_user(&restored));
    assert_eq!(
        retried.describe().action,
        Some(UpdateAction::DownloadUpdate)
    );

    // What the shell does continue is the step the acceptance already entered:
    // nothing else drives a download in flight, and the projection warned that
    // this one is the apply and the relaunch as well.
    let mut unstaged = UpdateLifecycle::new(InstallKind::AppImage, "1.0.0");
    unstaged.start_check().expect("check starts");
    unstaged.check_found("0.12.0").expect("found");
    unstaged.skip_offer().expect("the offer can be skipped");
    assert!(
        unstaged.describe().action_closes_the_app,
        "an unstaged skip is the one call that downloads, applies and relaunches"
    );
    let restored = unstaged
        .install_anyway()
        .expect("a skipped offer can still be installed")
        .clone();
    assert!(continues_without_the_user(&restored));
}

/// A hand-off that failed is an error, not a quieter success.
#[test]
fn a_failed_appimage_handoff_is_reported_as_a_failure() {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    session.lifecycle.start_check().expect("check starts");
    session.lifecycle.check_found("0.12.0").expect("found");
    session.lifecycle.start_download().expect("download starts");
    session
        .lifecycle
        .download_and_apply_failed("the updater could not be launched")
        .expect("the lane reports its own failure");

    let presentation = session.describe();
    assert!(
        presentation
            .updates_message
            .contains("the updater could not be launched")
    );
    assert_eq!(
        primary_update_action(&presentation),
        Some(UpdateAction::Retry)
    );
    assert_ne!(presentation.claim, VersionClaim::Current);
}

/// The restart is settled by the process that comes back, across the process
/// boundary the old lifecycle does not survive.
#[test]
fn a_restart_that_came_back_on_the_old_build_is_a_failure_not_a_success() {
    let stuck = LinuxUpdateSession::resumed(InstallKind::AppImage, Some("99.0.0".to_owned()));
    let presentation = stuck.describe();
    assert_ne!(presentation.claim, VersionClaim::Current);
    assert!(
        presentation.updates_message.contains("did not take effect"),
        "unexpected message: {}",
        presentation.updates_message
    );

    let landed =
        LinuxUpdateSession::resumed(InstallKind::AppImage, Some(APP_BUILD_VERSION.to_owned()));
    let presentation = landed.describe();
    assert_eq!(presentation.claim, VersionClaim::Current);
    assert!(presentation.updates_message.contains(APP_BUILD_VERSION));
}

/// The undecidable restart cannot arise on Linux: the running build is
/// compiled in whole, so every comparison the model makes across the restart
/// is decidable and lands on the success or the #660 failure — never on
/// "could not tell".
#[test]
fn a_linux_restart_is_always_decidable() {
    assert!(linux_running_version().is_complete());

    for pending in [
        APP_BUILD_VERSION,
        "99.0.0",
        "0.11.0",
        "0.11.0-beta.0.1",
        &format!("{APP_BUILD_VERSION}.1"),
    ] {
        let session = LinuxUpdateSession::resumed(InstallKind::AppImage, Some(pending.to_owned()));
        assert!(
            !matches!(
                session.lifecycle.state(),
                UpdateState::RestartUnverified { .. }
            ),
            "pending {pending} left the restart unverified against {APP_BUILD_VERSION}"
        );
    }
}

/// The marker settles exactly one restart: a stale record cannot keep
/// reporting an update that already landed.
#[test]
fn the_pending_restart_marker_is_consumed_once() {
    let cache_dir = unique_temp_dir("okp-pending-restart");
    let previous = env::var_os("OKP_LINUX_UPDATE_CACHE_DIR");
    // SAFETY: this test is single-threaded over the cache-dir override and
    // restores whatever it found.
    unsafe { env::set_var("OKP_LINUX_UPDATE_CACHE_DIR", cache_dir.path()) };

    assert_eq!(take_pending_restart(), None);
    record_pending_restart("0.12.0");
    assert_eq!(take_pending_restart().as_deref(), Some("0.12.0"));
    assert_eq!(take_pending_restart(), None);

    // SAFETY: same single-threaded restore.
    unsafe {
        match previous {
            Some(value) => env::set_var("OKP_LINUX_UPDATE_CACHE_DIR", value),
            None => env::remove_var("OKP_LINUX_UPDATE_CACHE_DIR"),
        }
    }
    cache_dir.close().expect("cache dir should be removed");
}

/// Flatpak and rpm are ordinary system-managed installs now, not special
/// cases: they report who updates them and are never polled.
#[test]
fn flatpak_and_rpm_report_their_owner_without_a_check() {
    for kind in [InstallKind::Flatpak, InstallKind::Rpm] {
        let session = LinuxUpdateSession::for_install_kind(kind);
        let presentation = session.describe();
        assert_eq!(presentation.capability, UpdateCapability::SystemManaged);
        assert_eq!(presentation.action, None);
        assert!(!update_checks_are_possible(kind));
        assert!(!session.offer_surface_visible());
        assert!(!presentation.updates_message.is_empty());
    }
    assert!(
        LinuxUpdateSession::for_install_kind(InstallKind::Flatpak)
            .describe()
            .updates_message
            .contains("Flatpak")
    );
}

/// A build no packaging owns says so instead of pretending to be current.
#[test]
fn a_dev_build_says_updates_are_disabled() {
    let session = LinuxUpdateSession::for_install_kind(InstallKind::DevBuild);
    let presentation = session.describe();
    assert_eq!(presentation.capability, UpdateCapability::Unmanaged);
    assert_eq!(presentation.claim, VersionClaim::NotApplicable);
    assert_eq!(presentation.action, None);
    assert!(!update_checks_are_possible(InstallKind::DevBuild));
}

/// The discovery lane follows the detected install kind, not a build-time
/// stamp: only the AppImage lane fetches something it can apply itself.
#[test]
fn the_discovery_lane_follows_the_detected_install_kind() {
    assert_eq!(
        candidate_install_lane(InstallKind::AppImage),
        CandidateInstallLane::AppImage
    );
    assert_eq!(
        candidate_install_lane(InstallKind::Deb),
        CandidateInstallLane::Debian
    );
    assert_eq!(
        candidate_install_lane(InstallKind::Rpm),
        CandidateInstallLane::SystemPackage
    );
    assert_eq!(
        candidate_install_lane(InstallKind::Flatpak),
        CandidateInstallLane::SystemPackage
    );
    assert_eq!(parse_install_kind(" Deb "), Some(InstallKind::Deb));
    assert_eq!(parse_install_kind("appimage"), Some(InstallKind::AppImage));
    assert_eq!(parse_install_kind("snap"), None);
}

/// Detection reads the process, and the ownership question is only asked when
/// the cheap evidence leaves the answer open — a Flatpak or a mounted AppImage
/// never spawns a package manager.
#[test]
fn install_evidence_is_gathered_from_the_process() {
    let evidence = process_install_evidence(false);
    assert_eq!(evidence.package_ownership, PackageOwnership::Unknown);
    assert_eq!(
        evidence.executable_path,
        env::current_exe()
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    );

    let flatpak = InstallEvidence {
        flatpak_id: Some("com.befeast.okplayer".to_owned()),
        ..process_install_evidence(false)
    };
    assert_eq!(detect_install_kind(&flatpak), InstallKind::Flatpak);

    let mounted = InstallEvidence {
        executable_path: Some("/tmp/.mount_OKPlay1a2b3/usr/bin/ok-player".to_owned()),
        ..InstallEvidence::default()
    };
    assert_eq!(detect_install_kind(&mounted), InstallKind::AppImage);

    let packaged = InstallEvidence {
        executable_path: Some("/usr/bin/ok-player".to_owned()),
        package_ownership: PackageOwnership::Dpkg,
        ..InstallEvidence::default()
    };
    assert_eq!(detect_install_kind(&packaged), InstallKind::Deb);
}

/// The operator's report (#707): a package manager upgraded the running `.deb`
/// install, and the session went on saying it was up to date. The surface now
/// says which build is installed, that this session is not it, and offers the
/// restart — without acquiring an in-app install on a lane that must never
/// have one.
#[test]
fn a_deb_install_replaced_underneath_the_session_asks_for_the_restart() {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::Deb);
    session.lifecycle.start_check().expect("check starts");
    session
        .lifecycle
        .check_found_none()
        .expect("the feed had nothing newer at the time");
    assert!(!session.offer_surface_visible());
    assert!(session.describe().updates_message.contains("up to date"));

    session
        .lifecycle
        .installed_version_observed("99.0.0")
        .expect("a newer installed build is a restart this session must mention");

    let presentation = session.describe();
    assert_eq!(
        presentation.claim,
        VersionClaim::Superseded {
            newer: "99.0.0".to_owned()
        }
    );
    assert_eq!(presentation.version_in_use, APP_BUILD_VERSION);
    assert!(
        presentation.updates_message.contains("99.0.0")
            && presentation.updates_message.contains("restart"),
        "unexpected message: {}",
        presentation.updates_message
    );
    assert!(
        presentation.about_message.contains("99.0.0")
            && presentation.about_message.contains("restart"),
        "About must agree with the Updates surface: {}",
        presentation.about_message
    );
    assert_eq!(
        primary_update_action(&presentation),
        Some(UpdateAction::RestartToUseInstalled)
    );
    assert!(presentation.action_closes_the_app);
    assert!(
        session.offer_surface_visible(),
        "a stale session is worth saying over the video"
    );

    // Still nothing this lane installs itself.
    assert!(session.lifecycle.start_download().is_err());
    assert!(session.lifecycle.start_apply().is_err());
    assert!(
        !UpdateAction::RestartToUseInstalled.applies_update_in_app(),
        "restarting into an installed build installs nothing"
    );
}

/// The reverse: the package manager rewrote the same version — a reinstall, or
/// a repository that re-published the build — and nothing is said.
#[test]
fn a_deb_install_rewritten_at_the_same_version_says_nothing() {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::Deb);
    session.lifecycle.start_check().expect("check starts");
    session.lifecycle.check_found_none().expect("nothing newer");

    assert!(
        session
            .lifecycle
            .installed_version_observed(APP_BUILD_VERSION)
            .is_err(),
        "the build already running is not a restart to ask for"
    );
    let presentation = session.describe();
    assert_eq!(presentation.claim, VersionClaim::Current);
    assert!(presentation.updates_message.contains("up to date"));
    assert!(!session.offer_surface_visible());
    assert_eq!(primary_update_action(&presentation), None);
}

/// Which lanes the shell can actually observe being replaced underneath a
/// running process, and why the others are not guessed at.
#[test]
fn only_the_deb_lane_can_observe_its_own_replacement() {
    assert!(install_replacement_is_observable(InstallKind::Deb));
    for kind in [
        // rpm reports a mangled version and flatpak keeps the running
        // deployment mounted, so neither can be answered from this file.
        InstallKind::Rpm,
        InstallKind::Flatpak,
        // The self-applying lanes record their own pending restart.
        InstallKind::AppImage,
        InstallKind::WindowsVelopack,
        InstallKind::DevBuild,
    ] {
        assert!(
            !install_replacement_is_observable(kind),
            "{kind} has no replacement signal in the executable's own path"
        );
    }
}

/// The owning package is read out of dpkg's answer rather than assumed.
#[test]
fn the_owning_package_is_parsed_out_of_the_dpkg_answer() {
    let binary = Path::new("/usr/lib/ok-player/ok-player");
    assert_eq!(
        owning_package_name("ok-player: /usr/lib/ok-player/ok-player\n", binary),
        Some("ok-player".to_owned())
    );
    assert_eq!(
        owning_package_name(
            "ok-player, ok-player-data: /usr/lib/ok-player/ok-player",
            binary
        ),
        Some("ok-player".to_owned())
    );
    // A diverted file is answered with the diversion first; the package that
    // owns the path is the line that names one.
    assert_eq!(
        owning_package_name(
            "diversion by okp-local from: /usr/lib/ok-player/ok-player\n\
             ok-player: /usr/lib/ok-player/ok-player\n",
            binary
        ),
        Some("ok-player".to_owned())
    );
    // An answer about some other path says nothing about this one.
    assert_eq!(
        owning_package_name("ok-player: /usr/bin/ok-player\n", binary),
        None
    );
    assert_eq!(owning_package_name("", binary), None);
}

/// The cheap half of the watch. dpkg unpacks the new file beside the old one
/// and renames it over the top, so the path keeps resolving and the inode
/// behind it moves; the size and the timestamp come out of the package and can
/// be identical (measured on the Debian QA host, reinstalling the very same
/// package left both untouched and moved the inode from 622920 to 623163).
/// A trigger that only looked at size and time would have watched that happen
/// and said nothing.
#[test]
fn a_binary_replaced_by_rename_is_a_different_file_at_the_same_size_and_time() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let installed = dir.path().join("ok-player");
    fs::write(&installed, b"the build that is running").expect("write the original");
    let before = InstalledFileIdentity::of(&installed).expect("the original is stat-able");

    // Same content, same length, same modification time — a new file all the
    // same, exactly as dpkg leaves one.
    let replacement = dir.path().join("ok-player.dpkg-new");
    fs::write(&replacement, b"the build that is running").expect("write the replacement");
    let original_times = fs::metadata(&installed).expect("the original still stats");
    fs::File::options()
        .write(true)
        .open(&replacement)
        .expect("open the replacement")
        .set_times(
            fs::FileTimes::new()
                .set_accessed(original_times.accessed().expect("an access time"))
                .set_modified(original_times.modified().expect("a modification time")),
        )
        .expect("carry the timestamps over, as dpkg does");
    fs::rename(&replacement, &installed).expect("rename over the running binary");

    let after = InstalledFileIdentity::of(&installed).expect("the new file is stat-able");
    assert_ne!(before, after, "a replaced binary is a different file");
    assert_eq!(
        (
            before.size,
            before.modified_seconds,
            before.modified_nanoseconds
        ),
        (
            after.size,
            after.modified_seconds,
            after.modified_nanoseconds
        ),
        "size and timestamp cannot be what tells the two apart"
    );
    assert_ne!(before.inode, after.inode, "the inode is what moved");

    // And an untouched file keeps its identity, so the watch stays quiet.
    assert_eq!(
        InstalledFileIdentity::of(&installed).expect("still stat-able"),
        after
    );
}

/// dpkg writes the new binary before it records the new version, so the first
/// answer about a file it is still unpacking can be the version being replaced.
/// Taking that at face value would adopt the new file as the one this session
/// is running and swallow the upgrade for the rest of the session — which is
/// exactly the silence #707 is about, reintroduced one layer down.
#[test]
fn a_package_database_that_has_not_caught_up_is_asked_again() {
    let not_behind = Err(UpdateTransitionError::NotBehindInstalled {
        installed: "0.11.0-beta.0.707.1".to_owned(),
    });
    assert_eq!(
        classify_replacement_answer(&Ok(()), 0),
        ReplacementAnswer::Behind
    );
    assert_eq!(
        classify_replacement_answer(&not_behind, 0),
        ReplacementAnswer::AskAgain,
        "the first not-ahead answer about a replaced file is not the last word"
    );
    assert_eq!(
        classify_replacement_answer(&not_behind, INSTALLED_VERSION_CONFIRMATIONS - 1),
        ReplacementAnswer::Settled,
        "re-asking is bounded: a version that is still not newer is not newer"
    );
    assert_eq!(
        classify_replacement_answer(&not_behind, u8::MAX),
        ReplacementAnswer::Settled,
        "the attempt count cannot wrap back into asking forever"
    );

    // A step in flight is neither: the observation stands and is re-offered.
    let in_flight = Err(UpdateTransitionError::NotAllowedFrom(
        UpdateState::Checking { carried: None },
    ));
    assert_eq!(
        classify_replacement_answer(&in_flight, INSTALLED_VERSION_CONFIRMATIONS),
        ReplacementAnswer::Deferred
    );
}

/// A `dpkg` query outstanding when the file is replaced *again* answers about
/// the file it asked about, not the one on disk now. Counting that answer
/// against the newer file would spend a budget that was never about it — after
/// a few of them the newer file would be adopted as the build this session
/// runs without its version ever being resolved, and that upgrade would never
/// be announced.
#[test]
fn answers_about_a_replaced_file_do_not_spend_the_next_files_budget() {
    let first = InstalledFileIdentity {
        device: 28,
        inode: 622920,
        size: 12_720_896,
        modified_seconds: 1_785_294_909,
        modified_nanoseconds: 0,
    };
    let second = InstalledFileIdentity {
        inode: 623_163,
        ..first
    };

    let mut answers = UnconfirmedAnswers::default();
    assert_eq!(answers.about(first), 0);
    for expected in 1..=3 {
        answers.count(first);
        assert_eq!(answers.about(first), expected);
    }

    // The file moved on: the next file is asked about from scratch, however
    // many answers the previous one collected.
    assert_eq!(
        answers.about(second),
        0,
        "a budget spent on one file cannot settle another"
    );
    answers.count(second);
    assert_eq!(answers.about(second), 1);
    assert_eq!(
        answers.about(first),
        0,
        "and counting the new file forgets the old one rather than keeping both"
    );

    answers.clear();
    assert_eq!(answers.about(second), 0);
}

/// The `.deb` lane hands what `dpkg-query` says to the shared ordering, which
/// is only sound while the two comparators agree.
///
/// Since #709 the string dpkg holds is the *encoding* of the build version
/// (`1:0.11.0~beta.0.209`), not the build version, so what the lane must get
/// right is the pair: decode the answer, then order it. The pairs below are the
/// shapes this packaging publishes, driven end to end — the encoded string a
/// real `dpkg-query` would print, through the same decode the watch does, into
/// the same ordering the lifecycle uses.
#[test]
fn the_deb_lane_orders_its_own_version_shapes_the_way_dpkg_does() {
    use okp_core::package_version::debian_version_for_build;
    use okp_core::update_lifecycle::{ReportedVersion, compare_reported_build_order};

    for (older, newer) in [
        ("0.11.0-beta.0.208", "0.11.0-beta.0.209"),
        ("0.11.0-beta.0.208", "0.11.0-beta.0.1000"),
        ("0.11.0-beta.0.9", "0.11.0-beta.0.10"),
        ("0.11.0-beta.1", "0.11.0-beta.2"),
        ("0.11.0-beta.0.208", "0.12.0-beta.0.1"),
        ("0.11.0-alpha.109", "0.11.0-beta.1"),
        // The shape the whole issue is about: the release outranks every
        // candidate that led to it, and the watch must read it that way too.
        ("0.11.0-beta.0.208", "0.11.0"),
        ("0.11.0", "0.11.1-beta.0.1"),
    ] {
        let reported_newer = build_version_of_installed_deb(
            &debian_version_for_build(newer).expect("this shape is packageable"),
        )
        .expect("what dpkg reports for a package this lane built is readable");
        let reported_older = build_version_of_installed_deb(
            &debian_version_for_build(older).expect("this shape is packageable"),
        )
        .expect("what dpkg reports for a package this lane built is readable");
        assert_eq!(reported_newer, newer);
        assert_eq!(reported_older, older);

        assert_eq!(
            compare_reported_build_order(
                &ReportedVersion::complete(reported_newer.clone()),
                &ReportedVersion::complete(reported_older.clone()),
            ),
            Some(std::cmp::Ordering::Greater),
            "{newer} is newer than {older}; the watch must agree"
        );
        assert_eq!(
            compare_reported_build_order(
                &ReportedVersion::complete(reported_older),
                &ReportedVersion::complete(reported_newer),
            ),
            Some(std::cmp::Ordering::Less),
            "and {older} must not be announced as a restart onto {newer}"
        );
    }
}

/// The other half of #709: a version this packaging never emits is not turned
/// into a claim about which build is installed.
///
/// The `1.0.0` → `1.0.0-1` pair is the one the two comparators disagree about —
/// dpkg calls it an upgrade because the revision outranks the bare version, the
/// semver-shaped ordering calls it a downgrade — and it is exactly the answer
/// that used to be handed to the lifecycle. Refusing to read it back means the
/// watch says nothing rather than something the two orderings contradict.
#[test]
fn a_dpkg_answer_this_packaging_never_emits_is_not_ordered_at_all() {
    for unreadable in [
        "",
        "1.0.0-1",
        "1:1.0.0-1",
        "0.11.0-beta.0.208",
        "0.11.0~beta.0.209",
        "2:0.11.0~beta.1",
    ] {
        assert_eq!(
            build_version_of_installed_deb(unreadable),
            None,
            "{unreadable:?} does not establish which build is installed"
        );
    }
}

/// The encoding is written twice — once in the packaging, which is shell, and
/// once here, for the shell that reads a version back — so the only thing worth
/// asserting is that the two are the same function.
///
/// This runs the packaging's copy rather than reading it: a text pin would pass
/// against a script that had been edited into disagreement anywhere the pin did
/// not look, which is exactly how a version scheme drifts.
#[test]
fn the_packaging_script_encodes_versions_the_way_the_shell_reads_them_back() {
    use okp_core::package_version::{build_version_from_debian_version, debian_version_for_build};

    let helper = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/linux-package-version.sh")
        .canonicalize()
        .expect("the shared version rule should be readable");
    let ask = |function: &str, argument: &str| -> Option<String> {
        let output = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!(r#". "$1"; {function} "$2""#))
            .arg("bash")
            .arg(&helper)
            .arg(argument)
            .output()
            .expect("the shared version rule should run");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };

    for build in [
        "0.11.0-beta.0.209",
        "0.11.0-beta.0.9",
        "0.11.0-beta.0.10",
        "0.11.0-beta.1",
        "0.11.0-alpha.109",
        "0.11.0",
        "1.0.0",
        "0.1.0-linux-alpha.112",
    ] {
        let packaged = ask("okp_debian_version_for_build", build);
        assert_eq!(
            packaged,
            debian_version_for_build(build),
            "the packaging and the shell must agree on how {build} is stamped"
        );
        let packaged = packaged.expect("this shape is packageable");
        assert_eq!(
            ask("okp_build_version_from_debian", &packaged),
            build_version_from_debian_version(&packaged),
            "and on which build {packaged} was made from"
        );
        assert_eq!(
            build_version_from_debian_version(&packaged).as_deref(),
            Some(build)
        );
    }

    // And on what neither may accept: a build version that would not round-trip,
    // and a version this packaging never emits.
    for refused in ["0.11.0~beta.1", "1:0.11.0", "0.11.0-"] {
        assert_eq!(ask("okp_debian_version_for_build", refused), None);
        assert_eq!(debian_version_for_build(refused), None);
    }
    for refused in ["0.11.0-beta.0.208", "1:1.0.0-1", "2:0.11.0~beta.1"] {
        assert_eq!(ask("okp_build_version_from_debian", refused), None);
        assert_eq!(build_version_from_debian_version(refused), None);
    }
}

/// Every preview state is reached by walking real transitions, so the visual
/// smoke fixtures cannot show a state the lifecycle cannot produce.
#[test]
fn update_previews_walk_real_transitions() {
    let deb = build_linux_update_preview(InstallKind::Deb, "available")
        .expect("an available offer previews on the deb lane");
    assert!(
        deb.describe()
            .updates_message
            .contains(PREVIEW_UPDATE_VERSION)
    );
    assert_eq!(
        primary_update_action(&deb.describe()),
        Some(UpdateAction::CopyUpgradeCommand)
    );

    let appimage = build_linux_update_preview(InstallKind::AppImage, "restart-pending")
        .expect("a pending restart previews on the AppImage lane");
    assert_eq!(
        primary_update_action(&appimage.describe()),
        Some(UpdateAction::RestartToFinish)
    );

    let replaced = build_linux_update_preview(InstallKind::Deb, "replaced-on-disk")
        .expect("a package upgrade under the session previews on the deb lane");
    assert_eq!(
        primary_update_action(&replaced.describe()),
        Some(UpdateAction::RestartToUseInstalled)
    );

    // The machine the operator was on: a published build, no way to fetch it, and the
    // repository instructions instead of an updater that would disagree (#725).
    let no_source = build_linux_update_preview(InstallKind::Deb, "no-apt-source")
        .expect("a machine with no apt source previews on the deb lane");
    let no_source = no_source.describe();
    assert_eq!(
        primary_update_action(&no_source),
        Some(UpdateAction::CopyRepositorySetup)
    );
    assert!(no_source.repository_setup.is_some());
    assert_eq!(no_source.upgrade_command, None);
    assert!(no_source.updates_message.contains(PREVIEW_UPDATE_VERSION));

    // ...and it is a different picture from the subscribed machine's.
    assert!(deb.describe().repository_setup.is_none());

    // The machine every .deb install is on at first launch (#726): the repository is
    // configured, apt has not read it, and the offer is a refresh rather than setup.
    let unread = build_linux_update_preview(InstallKind::Deb, "apt-source-unread")
        .expect("a configured-but-unread source previews on the deb lane");
    let unread = unread.describe();
    assert_eq!(
        primary_update_action(&unread),
        Some(UpdateAction::CopyRefreshCommand)
    );
    assert!(
        unread.repository_setup.is_none(),
        "this machine has a repository; offering to add one would overwrite its suite"
    );
    assert!(unread.refresh_command.is_some());
    assert_eq!(
        unread.upgrade_command, None,
        "apt has nothing to upgrade to until it has read the source"
    );

    // A state a lane cannot reach is not previewable there either.
    assert!(build_linux_update_preview(InstallKind::Deb, "restart-pending").is_none());
    assert!(build_linux_update_preview(InstallKind::AppImage, "nonsense").is_none());

    for preview in [
        "up-to-date",
        "checking",
        "skipped",
        "install-error",
        "error",
    ] {
        assert!(
            build_linux_update_preview(InstallKind::AppImage, preview).is_some(),
            "{preview} must be previewable on the self-applying lane"
        );
    }
}

/// A refresh over a standing offer keeps it on screen with its controls
/// disabled, and does not resurrect one the user skipped.
#[test]
fn a_refresh_keeps_the_offer_it_is_refreshing() {
    let mut session = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    session.lifecycle.start_check().expect("check starts");
    session.lifecycle.check_found("0.12.0").expect("found");
    session.lifecycle.start_check().expect("a refresh starts");

    let presentation = session.describe();
    assert!(!presentation.actions_enabled);
    assert_eq!(presentation.target_version.as_deref(), Some("0.12.0"));
    assert!(session.offer_surface_visible());

    let mut skipped = LinuxUpdateSession::for_install_kind(InstallKind::AppImage);
    skipped.lifecycle.start_check().expect("check starts");
    skipped.lifecycle.check_found("0.12.0").expect("found");
    skipped.lifecycle.skip_offer().expect("skippable");
    skipped.lifecycle.start_check().expect("a refresh starts");
    assert!(
        !skipped.offer_surface_visible(),
        "a re-check must not put a skipped version back on the player surface"
    );
}

/// The Settings block a system-managed install is shown when its own source is holding the
/// update (#759). What it replaced was a button into the desktop's system-wide updater; what
/// is there now is one command for one package, and a sentence saying who runs it.
#[test]
fn the_system_managed_block_offers_one_package_scoped_command_and_no_updater() {
    let subscribed = build_linux_update_preview(InstallKind::Deb, "apt-source-carries-it")
        .expect("a subscribed machine with a deliverable previews on the deb lane");
    let subscribed = subscribed.describe();

    assert_eq!(
        primary_update_action(&subscribed),
        Some(UpdateAction::CopyUpgradeCommand),
        "the surface that names the version hands over the command that installs it"
    );
    let command = subscribed
        .upgrade_command
        .expect("a machine whose source carries the build is given the command for it");
    assert!(command.contains("ok-player"), "{command}");
    assert!(!command.contains("pkexec"), "{command}");

    let block = upgrade_command_text(command);
    assert!(
        block.contains(command),
        "the block shows the command it tells the user to run: {block}"
    );
    assert!(
        block.contains("package manager installs this update"),
        "the block is honest about who applies it: {block}"
    );
    assert!(
        block.contains("without touching anything else on this system"),
        "the block says what it does not touch: {block}"
    );
    assert!(
        block.contains("whatever the new version needs"),
        "...and does not overpromise: a new version's dependencies come with it, as they \
         must for any command that installs the package at all: {block}"
    );
    assert!(
        subscribed.repository_setup.is_none() && subscribed.refresh_command.is_none(),
        "a machine whose source carries the build is not told to add or refresh one"
    );
    assert!(
        !primary_action_accessible_label(UpdateAction::CopyUpgradeCommand)
            .to_lowercase()
            .contains("software updater"),
        "the announced label is about this package, not about the desktop's updater"
    );
}

#[test]
fn candidate_22_check_bypasses_stale_shared_caches_and_selects_23() {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("candidate feed test server should bind");
    let address = listener
        .local_addr()
        .expect("candidate feed test address should resolve");
    let response_body = format!(
        r#"{{
  "channel": "candidate",
  "version": "0.11.0-beta.0.23",
  "build": 23,
  "commit_sha": "{}",
  "timestamp_utc": "2026-07-18T16:00:00Z",
  "acceptance": "accepted",
  "package": {{
    "name": "ok-player_0.11.0-beta.0.23_amd64.deb",
    "url": "https://example.invalid/ok-player_0.11.0-beta.0.23_amd64.deb",
    "size": 42,
    "sha256": "{}"
  }},
  "appimage": {{
    "package_id": "com.befeast.okplayer",
    "name": "com.befeast.okplayer-0.11.0-beta.0.23-linux-candidate-full.nupkg",
    "url": "https://example.invalid/com.befeast.okplayer-0.11.0-beta.0.23-linux-candidate-full.nupkg",
    "size": 84,
    "sha256": "{}",
    "sha1": "{}"
  }},
  "sha256sums_url": "https://example.invalid/SHA256SUMS-23.txt",
  "history": []
}}"#,
        "a".repeat(40),
        "b".repeat(64),
        "c".repeat(64),
        "d".repeat(40),
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("candidate feed test request should connect");
        let mut request = [0_u8; 4096];
        let request_len = std::io::Read::read(&mut stream, &mut request)
            .expect("candidate feed test request should be readable");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        std::io::Write::write_all(&mut stream, response.as_bytes())
            .expect("candidate feed test response should be writable");
        String::from_utf8(request[..request_len].to_vec())
            .expect("candidate feed test request should be UTF-8")
    });

    let update = fetch_linux_candidate_update_from_url(
        &format!("http://{address}/candidate.linux.json?fixture=1"),
        "publish-23",
        "0.11.0-beta.0.22",
    )
    .expect("candidate feed check should succeed")
    .expect("newer accepted candidate should be selected");
    assert_eq!(update.build, 23);

    let request = server
        .join()
        .expect("candidate feed test server should stop");
    let request = request.to_ascii_lowercase();
    assert!(
        request.starts_with(
            "get /candidate.linux.json?fixture=1&okp-cache-bust=publish-23 http/1.1\r\n"
        )
    );
    assert!(request.contains("\r\naccept: application/json\r\n"));
    assert!(request.contains("\r\ncache-control: no-cache\r\n"));
    assert!(request.contains("\r\npragma: no-cache\r\n"));
    assert!(request.contains("\r\nuser-agent: ok player linux\r\n"));
}

#[test]
fn candidate_feed_cache_bust_changes_for_every_check() {
    assert_ne!(candidate_feed_cache_bust(), candidate_feed_cache_bust());
}

#[test]
fn candidate_appimage_source_uses_the_manifest_bound_full_package() {
    let package = CandidateAppImage {
        package_id: "com.befeast.okplayer".to_owned(),
        name: "com.befeast.okplayer-0.11.0-beta.1.42-linux-candidate-full.nupkg".to_owned(),
        url: "https://example.invalid/linux-candidate/full.nupkg".to_owned(),
        size: 1234,
        sha256: "a".repeat(64),
        sha1: "b".repeat(40),
    };
    let asset = candidate_velopack_asset(&package, "0.11.0-beta.1.42");

    assert_eq!(asset.PackageId, package.package_id);
    assert_eq!(asset.Version, "0.11.0-beta.1.42");
    assert_eq!(asset.Type, "Full");
    assert_eq!(asset.FileName, package.name);
    assert_eq!(asset.SHA256, package.sha256);
    assert_eq!(asset.SHA1, package.sha1);
    assert_eq!(asset.Size, package.size);

    let builder = include_str!("../../../../scripts/build-linux-candidate.sh");
    assert!(builder.contains("OKP_LINUX_CHANNEL=linux-candidate"));
}

#[test]
fn linux_packages_stamp_their_update_install_lane() {
    let deb = include_str!("../../../../scripts/package-linux-deb.sh");
    let appimage = include_str!("../../../../scripts/package-linux-velopack.sh");

    assert!(deb.contains("OKP_PACKAGE_KIND=deb"));
    assert!(appimage.contains("OKP_PACKAGE_KIND=appimage"));
}

/// The Windows installed-tree assertion runs in an advisory lane and its own
/// tests run in another advisory lane, so the two properties that make it more
/// than a Test-Path loop are pinned here, in a required check.
#[test]
fn windows_installed_tree_assertion_keeps_a_size_floor_under_every_required_file() {
    let assertion = include_str!("../../../../scripts/assert-windows-installed-tree.ps1");

    // Existence is not enough: the ffmpeg fetch is best-effort, and an
    // interrupted download leaves a present-but-empty file that Test-Path
    // accepts. Each required entry carries a floor, and the floors are compared.
    for entry in [
        "OkPlayer.exe",
        "libmpv-2.dll",
        "ffmpeg.exe",
        "yt-dlp.exe",
        "deno.exe",
    ] {
        assert!(
            assertion.contains(entry),
            "the installed-tree assertion must still require {entry}"
        );
    }
    assert!(
        assertion.contains("MinBytes = 64KB"),
        "the application binary must carry a size floor"
    );
    assert_eq!(
        assertion.matches("MinBytes = 1MB").count(),
        4,
        "all four bundled 1MB+ natives - the playback engine, ffmpeg, yt-dlp, and deno - \
         must carry a size floor; a zero-byte binary otherwise passes"
    );
    assert!(
        assertion.contains("if ($size -lt $entry.MinBytes) {"),
        "the installed-tree assertion must compare each file against its floor"
    );

    // A floor cannot separate a complete binary from a partial one above it. The
    // launch step covers libmpv-2.dll - the app does not start without a working
    // engine - but nothing exercises ffmpeg, so the lane runs it explicitly.
    let workflow = include_str!("../../../../.github/workflows/windows-package.yml");
    assert!(
        workflow.contains("ffmpeg -hide_banner -version")
            || workflow.contains("$ffmpeg -hide_banner -version"),
        "the Windows lane must run the bundled ffmpeg, not just measure it"
    );
    // And it must cover every project the installer contains, not only the two
    // the app references directly.
    // Which files the lane's trigger covers is asserted against the *parsed* workflow
    // in scripts/tests/lane-split.Tests.sh - a count of a string in the file text
    // passes or fails on comments and duplicates, and broke the moment a trigger
    // was removed.
    // installer/build-velopack.ps1 copies both of these into the publish tree
    // with an unconditional Copy-Item, so renaming or deleting either breaks the
    // pack - and only this lane would notice.
}

#[test]
fn candidate_builder_defaults_below_beta_one_until_the_base_is_overridden() {
    use okp_core::candidate_build::candidate_version;
    use okp_core::update_selection::compare_versions;
    use std::cmp::Ordering;

    let builder = include_str!("../../../../scripts/build-linux-candidate.sh");
    assert!(
        builder.contains("VERSION_BASE=\"${OKP_CANDIDATE_VERSION_BASE:-0.11.0-beta.0}\""),
        "a clean builder invocation must use the pre-beta base while preserving the override"
    );
    assert!(builder.contains("version --base \"$VERSION_BASE\" --build \"$BUILD_NUMBER\""));
    assert!(builder.contains("--version \"$VERSION\""));
    assert!(builder.contains(">\"$OUT_DIR/candidate-build.json\""));

    let first = candidate_version("0.11.0-beta.0", 108).unwrap();
    let second = candidate_version("0.11.0-beta.0", 109).unwrap();
    assert_eq!(compare_versions(&second, &first), Ordering::Greater);
    assert_eq!(
        compare_versions("0.11.0-beta.1", &second),
        Ordering::Greater,
        "sequential pre-beta candidates must remain below the first public beta"
    );

    let post_beta = candidate_version("0.11.0-beta.1", 110).unwrap();
    assert_eq!(
        compare_versions(&post_beta, "0.11.0-beta.1"),
        Ordering::Greater,
        "the explicit post-beta base must move candidates above the public beta"
    );
}

#[test]
fn candidate_workflow_holds_one_close_on_exec_build_publish_section() {
    let runner = include_str!("../../../../scripts/run-linux-candidate-workflow.sh");
    let builder = include_str!("../../../../scripts/build-linux-candidate.sh");
    let publisher = include_str!("../../../../scripts/publish-linux-candidate.sh");

    assert!(runner.contains("\"$ROOT/scripts/build-linux-candidate.sh\""));
    assert!(runner.contains("\"$STATE_DIR/checkout/scripts/publish-linux-candidate.sh\""));
    assert!(runner.contains("BUNDLE=\"$(cat \"$STATE_DIR/last-bundle.path\")\""));
    assert!(builder.contains("OKP_CANDIDATE_LOCK_HELD"));
    assert!(publisher.contains("OKP_CANDIDATE_LOCK_HELD"));
    assert!(!builder.contains("exec 9>"));
    assert!(!publisher.contains("exec 9>"));
}

#[test]
fn candidate_publish_retry_reuses_exact_assets_and_keeps_pointer_last() {
    let publisher = include_str!("../../../../scripts/publish-linux-candidate.sh");
    let reuse = publisher
        .find("upload_exact_asset \"$BUNDLE/artifacts/deb/$deb_name\"")
        .expect("versioned asset reuse should be present");
    let pointer = publisher
        .find("gh release upload \"$TAG\" --repo \"$REPO\" \"$feed\" --clobber")
        .expect("candidate pointer upload should be present");

    assert!(
        reuse < pointer,
        "the rolling pointer must remain the commit point"
    );
    assert!(publisher.contains("cmp -s -- \"$source\" \"$existing_dir/$name\""));
    assert!(publisher.contains("pointer_committed=false"));
    assert!(publisher.contains("failed to restore the previous candidate pointer"));
    assert!(publisher.contains("gh release delete-asset \"$TAG\" \"$asset\""));
}

#[test]
fn fine_seek_readout_pairs_projected_timecode_with_frame_number() {
    // Fine seek forward on a 24 fps clip: the shared projection lands on the
    // exact target and the toast reports the matching frame number, exactly as
    // `seek_relative_with_readout` composes it from the observed snapshot.
    let playback = PlaybackState {
        time_pos: Some(30.0),
        duration: Some(120.0),
        container_fps: Some(24.0),
        ..PlaybackState::default()
    };
    let time = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    let target = seek_readout::seek_target(time, 5.0, duration);

    assert_eq!(target, 35.0);
    assert_eq!(
        seek_readout::format_readout(target, playback.container_fps),
        "00:35 · Frame 840"
    );
}

#[test]
fn frame_step_readout_reports_the_next_frame() {
    // Frame-forward from frame 120 (@24 fps) reports frame 121, mirroring
    // `frame_step_with_readout`.
    let playback = PlaybackState {
        time_pos: Some(5.0),
        duration: Some(120.0),
        container_fps: Some(24.0),
        ..PlaybackState::default()
    };
    let time = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    let target = seek_readout::frame_step_target(time, playback.container_fps, true, duration);

    assert_eq!(
        seek_readout::format_readout(target, playback.container_fps),
        "00:05 · Frame 121"
    );
}

#[test]
fn audio_only_seek_readout_shows_timecode_without_a_frame() {
    // Audio-only source: no container fps, so the readout is a bare timecode
    // and never emits a dangling "Frame" label.
    let playback = PlaybackState {
        time_pos: Some(58.0),
        duration: Some(240.0),
        container_fps: None,
        ..PlaybackState::default()
    };
    let time = playback.time_pos.unwrap_or(0.0).max(0.0);
    let duration = playback.duration.unwrap_or(0.0).max(0.0);
    let target = seek_readout::seek_target(time, 5.0, duration);

    assert_eq!(
        seek_readout::format_readout(target, playback.container_fps),
        "01:03"
    );
}

#[test]
fn format_duration_unknown_shows_live_sentinel_in_shell() {
    // The shell wires the duration total through the core helper, so a stream that
    // never reports a duration renders the live `--:--` instead of the broken `00:00`.
    assert_eq!(time_code::format_duration(None), "--:--");
    assert_eq!(time_code::format_duration(Some(0.0)), "--:--");
    assert_eq!(time_code::format_duration(Some(f64::NAN)), "--:--");
    assert_eq!(time_code::format_duration(Some(90.0)), "01:30");
}

#[test]
fn is_live_or_unknown_duration_only_for_urls_without_duration() {
    // The shell decides progress-only / live readout from this predicate (pure core).
    assert!(network_media::is_live_or_unknown_duration(true, None));
    assert!(!network_media::is_live_or_unknown_duration(
        true,
        Some(120.0)
    ));
    assert!(!network_media::is_live_or_unknown_duration(false, None));
}

#[test]
fn load_url_transitions_to_loading_and_records_retry_url() {
    // Handing a URL to the engine flips the surface to Loading and remembers the URL
    // for the in-canvas failure card's Retry action.
    let state = Rc::new(RefCell::new(PlayerState::default()));
    remember_loaded_url_source(&state, "https://example.com/live.m3u8".to_owned());

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Loading
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::url(
            "https://example.com/live.m3u8"
        ))
    );
    assert!(state.last_load_diagnostic.is_none());
}

#[test]
fn load_path_transitions_to_loading_and_records_retry_path() {
    // Handing a local file to the engine uses the same Loading surface and records
    // the path for the in-canvas failure card's Retry action.
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let path = PathBuf::from("/media/movie.mkv");
    remember_loaded_media_source(&state, path.clone());

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Loading
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::local(path))
    );
    assert!(state.last_load_diagnostic.is_none());
}

#[test]
fn source_generation_advances_on_reload_and_clear() {
    let state = Rc::new(RefCell::new(PlayerState::default()));

    remember_loaded_url(&state, "https://example.com/live.m3u8".to_owned());
    assert_eq!(state.borrow().source_generation, 1);

    remember_loaded_url(&state, "https://example.com/live.m3u8".to_owned());
    assert_eq!(state.borrow().source_generation, 2);

    clear_loaded_media_state(&state);
    let state = state.borrow();
    assert_eq!(state.source_generation, 3);
    assert_eq!(state.seek_generation, 0);
}

#[test]
fn initial_window_fit_is_consumed_once_per_source_generation() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let dimensions = VideoDimensions {
        width: 3840,
        height: 2160,
    };

    remember_loaded_url(&state, "https://example.com/movie.mp4".to_owned());
    assert!(observe_initial_window_fit(&state, Some(dimensions)));
    assert_eq!(
        take_initial_window_fit(&state),
        Some(window_fit::InitialFitRequest {
            source_generation: 1,
            video: window_fit::WindowSize {
                width: 3840,
                height: 2160,
            },
        })
    );
    assert!(!observe_initial_window_fit(&state, Some(dimensions)));
    assert_eq!(take_initial_window_fit(&state), None);

    remember_loaded_url(&state, "https://example.com/movie.mp4".to_owned());
    assert!(observe_initial_window_fit(&state, Some(dimensions)));
    assert_eq!(
        take_initial_window_fit(&state).map(|request| request.source_generation),
        Some(2)
    );
}

#[test]
fn missing_file_loaded_dimensions_do_not_consume_initial_window_fit() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let dimensions = VideoDimensions {
        width: 1920,
        height: 1080,
    };

    remember_loaded_url(&state, "https://example.com/live.m3u8".to_owned());
    assert!(!observe_initial_window_fit(&state, None));
    assert_eq!(take_initial_window_fit(&state), None);
    assert!(observe_initial_window_fit(&state, Some(dimensions)));
    assert_eq!(
        take_initial_window_fit(&state).map(|request| request.video),
        Some(window_fit::WindowSize {
            width: 1920,
            height: 1080,
        })
    );
    assert!(!observe_initial_window_fit(&state, Some(dimensions)));
    assert_eq!(take_initial_window_fit(&state), None);
}

#[test]
fn set_load_failure_transitions_and_records_card_actions() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    set_load_failure(
        &state,
        "https://example.com/missing.mp4".to_owned(),
        "libmpv error 404".to_owned(),
    );

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::url(
            "https://example.com/missing.mp4"
        ))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 404")
    );
}

#[test]
fn set_local_load_failure_records_retry_path() {
    // A local-file failure transitions the in-canvas surface and records the
    // path so Retry replays that same file.
    let state = Rc::new(RefCell::new(PlayerState::default()));
    let path = PathBuf::from("/media/movie.mkv");
    set_local_load_failure(&state, path.clone(), "libmpv error 7".to_owned());

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::local(path))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 7")
    );
}

#[test]
fn set_local_load_failure_replaces_stale_url_from_a_previous_load() {
    // A URL loaded earlier arms Retry for the stream. If a later local-file
    // `load_path` returns `Err`, the local failure must replace the old URL.
    let state = Rc::new(RefCell::new(PlayerState::default()));
    set_load_failure(
        &state,
        "https://example.com/live.m3u8".to_owned(),
        "libmpv error 412".to_owned(),
    );
    assert!(state.borrow().retry_load_source.is_some());

    let path = PathBuf::from("/media/movie.mkv");
    set_local_load_failure(&state, path.clone(), "libmpv error 7".to_owned());

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::local(path))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 7")
    );
}

#[test]
fn apply_endfile_error_marks_current_source_failed() {
    // A fresh EndFile::Error for the current URL transitions the surface to Failed
    // and stores the short reason for the in-canvas card.
    let state = Rc::new(RefCell::new(PlayerState {
        current_url: Some("https://example.com/live.m3u8".to_owned()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));

    apply_endfile_error(
        &state,
        412,
        None,
        Some("https://example.com/live.m3u8"),
        &[],
    );

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::url(
            "https://example.com/live.m3u8"
        ))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 412")
    );
}

#[test]
fn codec_failure_reported_at_eof_stays_on_the_failed_source() {
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/media/movie.mkv")),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(apply_endfile_eof_diagnostic(
        &state,
        None,
        Some("/media/movie.mkv"),
        &["[ffmpeg/video] Decoder not found for codec hevc".to_owned()],
    ));

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.kind),
        Some(okp_core::playback_failure::PlaybackFailureKind::MissingCodec)
    );
}

#[test]
fn runtime_decoder_message_does_not_fail_the_playing_source() {
    // A decoder log line does not say which stream it belongs to, so it is a
    // notice and not a verdict: the message is still diagnosed for the user,
    // but the source keeps playing and the failure surface is left untouched.
    let path = PathBuf::from("/media/h264-aac.mp4");
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    let notice = runtime_decoder_notice(
        &state,
        None,
        path.to_str(),
        &["vd: Failed to initialize a decoder for codec h264".to_owned()],
    )
    .expect("a decoder message for the current source is still diagnosed");
    assert_eq!(
        notice.kind,
        okp_core::playback_failure::PlaybackFailureKind::MissingCodec
    );

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Playing
    );
    assert!(state.last_load_diagnostic.is_none());
    assert!(state.retry_load_source.is_none());
}

#[test]
fn the_same_decoder_message_is_still_fatal_at_end_of_file() {
    // The contrast that carries the whole design: identical text, opposite
    // outcome. During playback it is a guess; at EOF libmpv has confirmed the
    // file did not play, so the source must still be failed there.
    let path = PathBuf::from("/media/h264-aac.mp4");
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(apply_endfile_eof_diagnostic(
        &state,
        None,
        path.to_str(),
        &["vd: Failed to initialize a decoder for codec h264".to_owned()],
    ));

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.kind),
        Some(okp_core::playback_failure::PlaybackFailureKind::MissingCodec)
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::local(path))
    );
}

#[test]
fn runtime_decoder_message_for_a_superseded_source_is_dropped() {
    // The warning belongs to source A; B is what the user is watching now, so
    // B must not be told about A's decoder problem.
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/media/source-b.mkv")),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(
        runtime_decoder_notice(
            &state,
            None,
            Some("/media/source-a.mkv"),
            &["vd: Failed to initialize a decoder for codec h264".to_owned()],
        )
        .is_none()
    );

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Playing
    );
    assert!(state.last_load_diagnostic.is_none());
    assert_eq!(
        state.current_file.as_deref(),
        Some(Path::new("/media/source-b.mkv"))
    );
}

#[test]
fn runtime_message_without_a_decoder_problem_is_not_reported() {
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/media/movie.mkv")),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(
        runtime_decoder_notice(
            &state,
            None,
            Some("/media/movie.mkv"),
            &["ao/pipewire: underrun recovered".to_owned()],
        )
        .is_none()
    );
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Playing
    );
}

#[test]
fn benign_eof_keeps_the_normal_playlist_path_available() {
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(PathBuf::from("/media/movie.mkv")),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(!apply_endfile_eof_diagnostic(
        &state,
        None,
        Some("/media/movie.mkv"),
        &["cplayer: finished playback".to_owned()],
    ));
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Playing
    );
}

#[test]
fn decoder_diagnostic_markers_distinguish_runtime_notice_from_fatal_verdicts() {
    let path = PathBuf::from("/media/h264-aac.mp4");
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    let (diagnostic, notice_marker) = runtime_decoder_notice_with_marker(
        &state,
        None,
        path.to_str(),
        &["vd: Failed to initialize a decoder for codec h264".to_owned()],
    )
    .expect("runtime decoder warning should emit a notice marker");
    assert_eq!(
        diagnostic.kind,
        okp_core::playback_failure::PlaybackFailureKind::MissingCodec
    );
    assert_eq!(notice_marker, "okp-decoder: notice kind=missing-codec");
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Playing
    );

    // Hardware-decoder fallback probes and superseded paths emit no marker.
    assert!(
        runtime_decoder_notice_with_marker(
            &state,
            None,
            path.to_str(),
            &["vd: Could not open codec. (hwdec=vaapi-copy)".to_owned()],
        )
        .is_none()
    );
    assert!(
        runtime_decoder_notice_with_marker(
            &state,
            None,
            Some("/media/older.mp4"),
            &["vd: Failed to initialize a decoder for codec h264".to_owned()],
        )
        .is_none()
    );

    // Stale EOF codec failure emits no fatal marker and leaves playback intact.
    assert!(
        apply_endfile_eof_diagnostic_with_marker(
            &state,
            None,
            Some("/media/older.mp4"),
            &["vd: Failed to initialize a decoder for codec h264".to_owned()],
        )
        .is_none()
    );
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Playing
    );

    // Confirmed EOF codec failure emits a fatal marker and marks the source failed.
    let eof_marker = apply_endfile_eof_diagnostic_with_marker(
        &state,
        None,
        path.to_str(),
        &["vd: Failed to initialize a decoder for codec h264".to_owned()],
    )
    .expect("confirmed EOF codec failure should emit a fatal marker");
    assert_eq!(
        eof_marker,
        "okp-decoder: fatal source=endfile-eof kind=missing-codec"
    );
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed
    );

    // EndFile::Error with a codec diagnostic emits a fatal marker; non-codec errors do not.
    let err_state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));
    let err_marker = apply_endfile_error_with_marker(
        &err_state,
        -13,
        None,
        path.to_str(),
        &["[ffmpeg/video] Decoder not found for codec hevc".to_owned()],
    )
    .expect("EndFile::Error with codec failure should emit a fatal marker");
    assert_eq!(
        err_marker,
        "okp-decoder: fatal source=endfile-error error=-13 kind=missing-codec"
    );

    let non_codec_state = Rc::new(RefCell::new(PlayerState {
        current_url: Some("https://example.com/missing.m3u8".to_owned()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));
    assert!(
        apply_endfile_error_with_marker(
            &non_codec_state,
            -13,
            None,
            Some("https://example.com/missing.m3u8"),
            &["stream: HTTP error 404".to_owned()],
        )
        .is_none()
    );

    let combined = format!("{notice_marker}\n{eof_marker}\n{err_marker}\n");
    assert_eq!(
        okp_core::playback_failure::parse_decoder_markers(&combined),
        okp_core::playback_failure::DecoderMarkerCounts {
            notice: 1,
            fatal: 2,
        }
    );
}

#[test]
fn eof_without_an_auto_advance_target_returns_to_idle() {
    let path = PathBuf::from("/media/movie.mkv");
    let item = PlaylistItem::Local(path.clone());
    let mut playlist = Playlist::from_items(vec![item.clone()], Some(&item), false);
    playlist.set_auto_advance(false);
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path),
        playlist: playlist.into(),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    }));

    assert!(!advance_playlist_on_eof(&state));

    let state = state.borrow();
    assert!(state.current_file.is_none());
    assert!(state.playlist.list().items().is_empty());
    assert_eq!(state.media_load_state, network_media::MediaLoadState::Idle);
}

struct RecordingProgressSink(Rc<RefCell<Vec<progress_report::ProgressEvent>>>);

impl progress_report::ProgressSink for RecordingProgressSink {
    fn report(&mut self, event: progress_report::ProgressEvent) {
        self.0.borrow_mut().push(event);
    }
}

#[test]
fn eof_without_a_history_row_still_reports_the_completion() {
    // A clip shorter than the progress-persistence interval never gets a history
    // row, so `mark_finished` has nothing to finish. Reporting progress and
    // listing a file in History are independent concerns: the sink is still owed
    // the final 100% update and the `Watched` event, taken from the duration the
    // pump carried on the `EndFile` event (#768).
    let path = PathBuf::from("/media/short-clip.mkv");
    let events = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Playing,
        progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
            events.clone(),
        )),
        ..PlayerState::default()
    }));

    finish_current_progress(&state, None, Some("/media/short-clip.mkv"), Some(7.5));

    assert_eq!(
        events.borrow().as_slice(),
        &[
            progress_report::ProgressEvent::Progress(progress_report::ProgressUpdate {
                media: "/media/short-clip.mkv".to_owned(),
                position_seconds: 7.5,
                duration_seconds: 7.5,
                fraction: 1.0,
            }),
            progress_report::ProgressEvent::Watched(progress_report::WatchedUpdate {
                media: "/media/short-clip.mkv".to_owned(),
                position_seconds: 7.5,
                duration_seconds: 7.5,
            }),
        ]
    );
    // Finishing must not start listing files that were never listed: the history
    // stays without a row for the clip.
    let mut state = state.borrow_mut();
    assert!(
        state
            .history
            .resume_position_for_source(&PlaylistItem::Local(path.clone()))
            .is_none()
    );
    assert_eq!(
        state
            .history
            .mark_source_finished(&PlaylistItem::Local(path.clone()), false),
        None
    );
}

#[test]
fn eof_without_a_history_row_or_a_usable_duration_stays_silent() {
    // No row and no observed duration: there is nothing truthful to report, so
    // the sink hears nothing and the history is still not written. An invalid
    // carried duration is treated the same as an absent one.
    for ended_duration in [None, Some(f64::NAN), Some(0.0), Some(-3.0)] {
        let path = PathBuf::from("/media/short-clip.mkv");
        let events = Rc::new(RefCell::new(Vec::new()));
        let state = Rc::new(RefCell::new(PlayerState {
            current_file: Some(path.clone()),
            media_load_state: network_media::MediaLoadState::Playing,
            progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
                events.clone(),
            )),
            ..PlayerState::default()
        }));

        finish_current_progress(&state, None, Some("/media/short-clip.mkv"), ended_duration);

        assert!(events.borrow().is_empty());
        assert!(
            state
                .borrow()
                .history
                .resume_position_for_source(&PlaylistItem::Local(path.clone()))
                .is_none()
        );
    }
}

#[test]
fn youtube_url_eof_marks_history_finished_and_respects_private_session() {
    let url = "https://www.youtube.com/watch?v=vidFinish01".to_owned();
    let source = PlaylistItem::Url(url.clone());
    let events = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::new(RefCell::new(PlayerState {
        current_url: Some(url.clone()),
        resolved_engine_url: Some("okpyt://stream-1".to_owned()),
        media_load_state: network_media::MediaLoadState::Playing,
        progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
            events.clone(),
        )),
        ..PlayerState::default()
    }));
    {
        let mut s = state.borrow_mut();
        s.history.prepare(&source, None, true);
        s.history.dispatched(
            source.clone(),
            true,
            okp_core::history::HistoryOpenIntent::Explicit,
        );
    }
    history_media_loaded(&state);

    finish_current_progress(&state, None, Some("okpyt://stream-1"), Some(120.0));

    assert!(
        state.borrow().history.search("").iter().any(|entry| {
            entry.source() == source
                && entry.state_kind == okp_core::history_format::HistoryStateKind::Finished
        }),
        "YouTube URL must be marked finished in History on EOF"
    );
    assert!(
        events
            .borrow()
            .iter()
            .any(|event| matches!(event, progress_report::ProgressEvent::Watched(_))),
        "YouTube URL must emit a Watched event on EOF"
    );

    // Negative control: Private Session must not persist watched state or emit progress.
    let private_url = "https://www.youtube.com/watch?v=vidPrivate1".to_owned();
    let private_source = PlaylistItem::Url(private_url.clone());
    let private_events = Rc::new(RefCell::new(Vec::new()));
    let private_state = Rc::new(RefCell::new(PlayerState {
        current_url: Some(private_url),
        resolved_engine_url: Some("okpyt://stream-2".to_owned()),
        media_load_state: network_media::MediaLoadState::Playing,
        private_session: true,
        progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
            private_events.clone(),
        )),
        ..PlayerState::default()
    }));
    {
        let mut s = private_state.borrow_mut();
        s.history.set_private(true);
        s.history.prepare(&private_source, None, true);
        s.history.dispatched(
            private_source.clone(),
            true,
            okp_core::history::HistoryOpenIntent::Explicit,
        );
    }
    history_media_loaded(&private_state);

    finish_current_progress(&private_state, None, Some("okpyt://stream-2"), Some(120.0));

    assert!(
        !private_state
            .borrow()
            .history
            .search("")
            .iter()
            .any(|entry| entry.source() == private_source),
        "Private Session must not persist a finished YouTube URL in History"
    );
    assert!(
        private_events.borrow().is_empty(),
        "Private Session must not emit progress/watched events"
    );
}

#[test]
fn idle_return_smoke_waits_for_natural_eof_before_welcome_capture() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let stop = smoke
        .split_once("stop_app() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwait_for_pid_file_alive"))
        .map(|(body, _)| body)
        .expect("idle-return shutdown helper");
    let eof_flow = smoke
        .split_once("eof_log=eof-app")
        .and_then(|(_, tail)| tail.split_once("\nclose_log=close-app"))
        .map(|(body, _)| body)
        .expect("EOF smoke flow");

    let loaded_probe = eof_flow
        .find("idle-return-smoke: file-loaded")
        .expect("file-loaded lifecycle probe");
    let eof_probe = eof_flow
        .find("idle-return-smoke: eof-idle")
        .expect("natural-EOF idle probe");
    let welcome_probe = eof_flow
        .find("assert_idle_capture")
        .expect("Welcome identity probe");
    assert!(loaded_probe < eof_probe);
    assert!(eof_probe < welcome_probe);
    assert!(!eof_flow.contains("sleep 7"));
    assert!(eof_flow.contains("eof-app-retry"));
    assert!(eof_flow.contains("eof_launch_retry=pass"));
    assert!(eof_flow.contains("eof_file_loaded 60"));
    assert_eq!(eof_flow.matches("eof-app-retry").count(), 1);
    assert_eq!(eof_flow.matches("eof_launch_retry=pass").count(), 1);
    assert_eq!(eof_flow.matches("idle-return-smoke: eof-idle").count(), 1);
    assert_eq!(eof_flow.matches("assert_idle_capture").count(), 1);

    assert!(smoke.contains("identity > 0.012"));
    assert!(smoke.contains("magenta < 0.35"));
    assert!(smoke.contains("idle-return-smoke: close-idle"));
    assert!(smoke.contains("residual_welcome_decoder_retired"));
    assert!(smoke.contains("residual_welcome_hidden=pass"));
    assert!(smoke.contains("residual_shutdown_decoder_retired"));
    assert!(smoke.contains("OKP_DEBUG_WINDOW_FIT=1"));
    assert!(smoke.contains("CONTINUE_WATCHING_IDENTITY_CROP='300x170+210+60'"));
    assert!(smoke.contains("OKP_DEBUG_IDLE_RETURN_SMOKE=1 OKP_DEBUG_INTERACTIONS=1"));
    assert!(smoke.contains("Residual initial Continue Watching"));
    assert!(smoke.contains("export GSK_RENDERER=cairo"));
    assert!(smoke.contains("-crop 1120x638+0+42"));
    assert!(smoke.contains("X11_APP_CLEAR_WAITER=\"$ROOT/scripts/wait-for-x11-app-clear.sh\""));
    assert!(!smoke.contains("timeout 60s \"$BINARY\""));
    assert!(!smoke.contains("timeout 30s \"$BINARY\""));
    assert!(stop.contains("local stopped_pid=\"$app_pid\""));
    assert!(stop.contains("\"$X11_APP_CLEAR_WAITER\" \"$stopped_pid\" \"$diagnostics\""));
    assert!(stop.contains("org.freedesktop.DBus.NameHasOwner"));
    assert!(stop.contains("'(false,)'"));
    assert!(stop.contains("'(true,)'"));
    assert!(stop.contains("bus_state=\"unreachable\""));
    assert!(!stop.contains("gdbus introspect"));
    assert!(stop.contains("shutdown-timeout"));
    assert!(stop.contains("kill -KILL \"$stopped_pid\""));
    assert!(stop.contains("local stopped_pgid=\"$app_pgid\""));
    assert!(stop.contains("wait -n -p completed_pid \"$stopped_pid\" \"$timer_pid\""));
    assert!(stop.contains("process_group_has_live_members \"$stopped_pgid\""));
    assert!(stop.contains("kill -KILL -- \"-$stopped_pgid\""));
    assert!(stop.contains("kill \"$timer_pid\""));
    assert!(smoke.contains("setsid env OKP_DEBUG_IDLE_RETURN_SMOKE=1"));
    assert!(smoke.contains("setsid env -u OKP_DISABLE_MPRIS"));
    assert!(smoke.contains("kill -TERM -- \"-$app_pgid\""));
    assert!(smoke.contains("kill -KILL -- \"-$app_pgid\""));
    assert!(
        stop.find("wait \"$stopped_pid\"")
            < stop.find("\"$X11_APP_CLEAR_WAITER\" \"$stopped_pid\" \"$diagnostics\"")
    );

    let close_flow = smoke
        .split_once("close_log=close-app")
        .and_then(|(_, tail)| tail.split_once("\nstop_app\n\nfor name in eof-idle"))
        .map(|(body, _)| body)
        .expect("Close Media smoke flow");
    assert!(close_flow.contains("close-app-retry"));
    assert!(close_flow.contains("close_media_launch_retry=pass"));
    assert!(close_flow.contains("close_media_file_loaded 60"));
    assert_eq!(close_flow.matches("close-app-retry").count(), 1);
    assert_eq!(
        close_flow.matches("close_media_launch_retry=pass").count(),
        1
    );
    assert_eq!(
        close_flow.matches("idle-return-smoke: close-idle").count(),
        1
    );
    assert_eq!(close_flow.matches("assert_idle_capture").count(), 1);
    // Closing part-way through leaves the fixture partially watched, so this phase
    // returns to the populated Continue-watching welcome and not the empty hero the
    // other two phases return to. The capture waits for the shelf's own plane to be
    // published and is measured over the crop that state owns - reading the empty
    // hero's crop there made a shelf laid out on a grid look like a broken canvas
    // (#702, #703).

    let residual_flow = smoke
        .split_once("run_residual_open_regression() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwindow_id="))
        .map(|(body, _)| body)
        .expect("idle-return residual-open flow");
    let player_ready = residual_flow
        .find("startup launch lifecycle: player ready")
        .expect("player readiness probe");
    let open_uri = residual_flow.find("OpenUri").expect("MPRIS open request");
    assert!(player_ready < open_uri);

    let bridge = include_str!("mpv_bridge.rs");
    let idle_projection = bridge
        .split("let idle_surface_hidden")
        .nth(1)
        .and_then(|source| source.split("lyrics_surface.update").next())
        .expect("idle surface lifecycle projection");
    assert!(idle_projection.contains("thumbnails::suspend_poster_generation()"));
    assert!(idle_projection.contains("} else {\n            empty_surface.refresh"));

    let lifecycle = include_str!("track_popovers.rs");
    assert!(lifecycle.contains("idle-return-smoke: file-loaded"));
    assert!(lifecycle.contains("idle-return-smoke: eof-idle"));
    let playback = include_str!("playback.rs");
    assert!(playback.contains("idle-return-smoke: close-idle"));
}

#[test]
fn idle_return_smoke_retries_the_close_fixture_startup_boundary() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let wait_for_marker = smoke
        .split_once("probe_log_marker() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nlaunch_fixture()"))
        .map(|(body, _)| format!("probe_log_marker() {{{body}\n}}"))
        .expect("log marker helper");
    let close_flow = smoke
        .split_once("close_log=close-app")
        .and_then(|(_, tail)| tail.split_once("\nstop_app\n\nfor name in eof-idle"))
        .map(|(body, _)| body)
        .expect("Close Media smoke flow");
    let root = unique_temp_dir("okp-idle-return-close-retry");
    let probe = format!(
        r#"set -euo pipefail
{wait_for_marker}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
app_pid=4242
window_id=17
CONTINUE_WATCHING_IDENTITY_CROP='300x170+210+60'
launch_count=0
stop_count=0
capture_crop=none
: >"$OUT_DIR/markers.txt"
launch_fixture() {{
  launch_count=$((launch_count + 1))
  : >"$OUT_DIR/$1.log"
  if (( launch_count == 2 )); then
    printf '%s\n' 'idle-return-smoke: file-loaded' 'idle-return-smoke: close-idle' \
      'interaction: geometry part=recent-card-0 reason=layout seq=9 local-x=220.0 local-y=145.0 w=194.0 h=110.0 interactive=1' \
      >"$OUT_DIR/$1.log"
  fi
}}
stop_app() {{ stop_count=$((stop_count + 1)); }}
xdotool() {{ return 0; }}
kill() {{ return 0; }}
sleep() {{ return 0; }}
rg() {{
  [[ "$1" == "-q" && "$2" == "-F" ]] || return 2
  local marker="$3" line
  printf '%s\n' "$marker" >>"$OUT_DIR/markers.txt"
  while IFS= read -r line; do
    [[ "$line" == *"$marker"* ]] && return 0
  done <"$4"
  return 1
}}
assert_idle_capture() {{ capture_crop="${{4:-default}}"; return 0; }}
close_log=close-app
{close_flow}
stop_app
shelf_marker=no
grep -q 'part=recent-card-0' "$OUT_DIR/markers.txt" && shelf_marker=yes
printf 'launch_count=%s\nstop_count=%s\ncapture_crop=%s\nshelf_marker=%s\n' \
  "$launch_count" "$stop_count" "$capture_crop" "$shelf_marker"
"#,
        out = root.path().display()
    );
    let output = std::process::Command::new("bash")
        .args(["-c", &probe])
        .output()
        .expect("close startup retry probe should run");
    assert!(
        output.status.success(),
        "retry probe should pass: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The crop and the marker are read out of the run, so a flow that waits for
    // nothing, or measures the empty-welcome hero, fails here rather than passing on
    // the strength of those strings still being somewhere in the file.
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "launch_count=2\nstop_count=2\ncapture_crop=300x170+210+60\nshelf_marker=yes\n"
    );
    let results = fs::read_to_string(root.path().join("results.txt"))
        .expect("retry evidence should be written");
    assert!(results.contains("close_media_file_loaded=pass"));
    assert!(results.contains("close_media_launch_retry=pass"));
    assert!(results.contains("close_media_transition=pass"));
    assert!(results.contains("close_media_shelf_reported=pass"));
}

#[test]
fn idle_return_smoke_retries_the_eof_fixture_startup_boundary() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let wait_for_marker = smoke
        .split_once("probe_log_marker() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nlaunch_fixture()"))
        .map(|(body, _)| format!("probe_log_marker() {{{body}\n}}"))
        .expect("log marker helper");
    let eof_flow = smoke
        .split_once("eof_log=eof-app")
        .and_then(|(_, tail)| tail.split_once("\nclose_log=close-app"))
        .map(|(body, _)| body)
        .expect("EOF smoke flow");
    let root = unique_temp_dir("okp-idle-return-eof-retry");
    let probe = format!(
        r#"set -euo pipefail
{wait_for_marker}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
app_pid=4242
window_id=17
CONTINUE_WATCHING_IDENTITY_CROP='300x170+210+60'
launch_count=0
stop_count=0
launch_fixture() {{
  launch_count=$((launch_count + 1))
  : >"$OUT_DIR/$1.log"
  if (( launch_count == 2 )); then
    printf '%s\n' 'idle-return-smoke: file-loaded' 'idle-return-smoke: eof-idle' \
      >"$OUT_DIR/$1.log"
  fi
}}
stop_app() {{ stop_count=$((stop_count + 1)); }}
xdotool() {{ return 0; }}
kill() {{ return 0; }}
sleep() {{ return 0; }}
rg() {{
  [[ "$1" == "-q" && "$2" == "-F" ]] || return 2
  local marker="$3" line
  while IFS= read -r line; do
    [[ "$line" == *"$marker"* ]] && return 0
  done <"$4"
  return 1
}}
assert_idle_capture() {{ return 0; }}
eof_log=eof-app
{eof_flow}
printf 'launch_count=%s\nstop_count=%s\n' "$launch_count" "$stop_count"
"#,
        out = root.path().display()
    );
    let output = std::process::Command::new("bash")
        .args(["-c", &probe])
        .output()
        .expect("EOF startup retry probe should run");
    assert!(
        output.status.success(),
        "retry probe should pass: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "launch_count=2\nstop_count=2\n"
    );
    let results = fs::read_to_string(root.path().join("results.txt"))
        .expect("retry evidence should be written");
    assert!(results.contains("eof_file_loaded=pass"));
    assert!(results.contains("eof_launch_retry=pass"));
    assert!(results.contains("eof_idle_transition=pass"));
}

#[test]
fn idle_return_smoke_rejects_an_early_exit_instead_of_retrying() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let wait_for_marker = smoke
        .split_once("probe_log_marker() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nlaunch_fixture()"))
        .map(|(body, _)| format!("probe_log_marker() {{{body}\n}}"))
        .expect("log marker helper");
    let eof_flow = smoke
        .split_once("eof_log=eof-app")
        .and_then(|(_, tail)| tail.split_once("\nclose_log=close-app"))
        .map(|(body, _)| body)
        .expect("EOF smoke flow");
    let close_flow = smoke
        .split_once("close_log=close-app")
        .and_then(|(_, tail)| tail.split_once("\nstop_app\n\nfor name in eof-idle"))
        .map(|(body, _)| body)
        .expect("Close Media smoke flow");

    for (name, setup, flow, diagnostic, retry_token) in [
        (
            "eof",
            "eof_log=eof-app",
            eof_flow,
            "EOF startup process exited before FileLoaded; refusing retry",
            "eof_launch_retry=pass",
        ),
        (
            "close",
            "close_log=close-app",
            close_flow,
            "Close Media startup process exited before FileLoaded; refusing retry",
            "close_media_launch_retry=pass",
        ),
    ] {
        let root = unique_temp_dir(&format!("okp-idle-return-{name}-early-exit"));
        let probe = format!(
            r#"set -euo pipefail
{wait_for_marker}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
app_pid=4242
window_id=17
launch_count=0
stop_count=0
trap 'printf "launch_count=%s\nstop_count=%s\n" "$launch_count" "$stop_count" >"$OUT_DIR/counts.txt"' EXIT
launch_fixture() {{
  launch_count=$((launch_count + 1))
  : >"$OUT_DIR/$1.log"
}}
stop_app() {{ stop_count=$((stop_count + 1)); }}
xdotool() {{ return 0; }}
kill() {{ return 1; }}
sleep() {{ return 0; }}
rg() {{ return 1; }}
assert_idle_capture() {{ return 0; }}
{setup}
{flow}
"#,
            out = root.path().display()
        );
        let output = std::process::Command::new("bash")
            .args(["-c", &probe])
            .output()
            .expect("early-exit startup probe should run");
        assert_eq!(
            output.status.code(),
            Some(1),
            "{name} early exit must fail closed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{name} diagnostic should distinguish exit from stall"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("counts.txt"))
                .expect("early-exit counters should be recorded"),
            "launch_count=1\nstop_count=1\n"
        );
        let results = fs::read_to_string(root.path().join("results.txt")).unwrap_or_default();
        assert!(!results.contains(retry_token));
    }
}

#[test]
fn idle_return_smoke_preserves_early_exit_classification_after_retry() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let wait_for_marker = smoke
        .split_once("probe_log_marker() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nlaunch_fixture()"))
        .map(|(body, _)| format!("probe_log_marker() {{{body}\n}}"))
        .expect("log marker helpers");
    let eof_flow = smoke
        .split_once("eof_log=eof-app")
        .and_then(|(_, tail)| tail.split_once("\nclose_log=close-app"))
        .map(|(body, _)| body)
        .expect("EOF smoke flow");
    let close_flow = smoke
        .split_once("close_log=close-app")
        .and_then(|(_, tail)| tail.split_once("\nstop_app\n\nfor name in eof-idle"))
        .map(|(body, _)| body)
        .expect("Close Media smoke flow");

    for (name, setup, flow, label, retry_token) in [
        (
            "eof",
            "eof_log=eof-app",
            eof_flow,
            "eof_file_loaded process exited before marker: idle-return-smoke: file-loaded",
            "eof_launch_retry=pass",
        ),
        (
            "close",
            "close_log=close-app",
            close_flow,
            "close_media_file_loaded process exited before marker: idle-return-smoke: file-loaded",
            "close_media_launch_retry=pass",
        ),
    ] {
        let root = unique_temp_dir(&format!("okp-idle-return-{name}-retry-exit"));
        let probe = format!(
            r#"set -euo pipefail
{wait_for_marker}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
app_pid=4242
window_id=17
launch_count=0
stop_count=0
trap 'printf "launch_count=%s\nstop_count=%s\n" "$launch_count" "$stop_count" >"$OUT_DIR/counts.txt"' EXIT
launch_fixture() {{
  launch_count=$((launch_count + 1))
  : >"$OUT_DIR/$1.log"
}}
stop_app() {{ stop_count=$((stop_count + 1)); }}
xdotool() {{ return 0; }}
kill() {{
  if [[ "${{1:-}}" == -0 && "$launch_count" -ge 2 ]]; then
    return 1
  fi
  return 0
}}
sleep() {{ return 0; }}
rg() {{ return 1; }}
assert_idle_capture() {{ return 0; }}
{setup}
{flow}
"#,
            out = root.path().display()
        );
        let output = std::process::Command::new("bash")
            .args(["-c", &probe])
            .output()
            .expect("retry early-exit probe should run");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name} retry exit should preserve the probe classification: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(label),
            "{name} retry exit should have a distinct diagnostic"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("counts.txt"))
                .expect("retry-exit counters should be recorded"),
            "launch_count=2\nstop_count=1\n"
        );
        let results = fs::read_to_string(root.path().join("results.txt")).unwrap_or_default();
        assert!(!results.contains(retry_token));
    }
}

#[test]
fn idle_return_smoke_bounds_shutdown_of_a_term_resistant_process() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let stop = smoke
        .split_once("process_group_has_live_members() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwait_for_pid_file_alive"))
        .map(|(body, _)| format!("process_group_has_live_members() {{{body}\n}}"))
        .expect("idle-return shutdown helpers");
    let root = unique_temp_dir("okp-idle-return-bounded-shutdown");
    let probe = format!(
        r#"set -euo pipefail
{stop}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
STOP_TIMEOUT_SECONDS=1
X11_APP_CLEAR_WAITER=/bin/true
setsid bash -c 'trap "" TERM; while :; do sleep 1; done' &
app_pid=$!
app_pgid=$app_pid
sleep 0.2
stop_app
"#,
        out = root.path().display()
    );
    let started = std::time::Instant::now();
    let output = std::process::Command::new("timeout")
        .args(["--kill-after=1s", "5s", "bash", "-c", &probe])
        .output()
        .expect("bounded shutdown probe should run");
    assert_eq!(
        output.status.code(),
        Some(1),
        "stop_app should report its own bounded failure: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(String::from_utf8_lossy(&output.stderr).contains("did not exit within 1s after TERM"));
    assert!(
        fs::read_dir(root.path())
            .expect("shutdown evidence directory")
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .ends_with("-shutdown-timeout")),
        "watchdog timeout marker should be retained as failure evidence"
    );
}

#[test]
fn idle_return_smoke_does_not_report_a_waitable_zombie_as_timed_out() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let stop = smoke
        .split_once("process_group_has_live_members() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwait_for_pid_file_alive"))
        .map(|(body, _)| format!("process_group_has_live_members() {{{body}\n}}"))
        .expect("idle-return shutdown helpers");
    let root = unique_temp_dir("okp-idle-return-zombie-shutdown");
    let probe = format!(
        r#"set -euo pipefail
{stop}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
STOP_TIMEOUT_SECONDS=1
X11_APP_CLEAR_WAITER=/bin/true
app_pid=4242
app_pgid=4242
kill() {{
  printf '%s\n' "$*" >>"$OUT_DIR/kill-calls.txt"
  return 0
}}
sleep() {{ return 0; }}
wait() {{
  if [[ "${{1:-}}" == -n ]]; then
    printf -v "$3" '%s' "$timer_pid"
  fi
  return 0
}}
pgrep() {{
  printf '4242\n'
}}
ps() {{ printf 'Z\n'; }}
gdbus() {{ printf '(false,)\n'; }}
stop_app
"#,
        out = root.path().display()
    );
    let output = std::process::Command::new("bash")
        .args(["-c", &probe])
        .output()
        .expect("zombie shutdown probe should run");
    assert!(
        output.status.success(),
        "a waitable zombie is a completed child: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.path().join("stop-4242-shutdown-timeout").exists());
    assert!(
        !fs::read_to_string(root.path().join("kill-calls.txt"))
            .expect("kill calls should be recorded")
            .lines()
            .any(|line| line.starts_with("-KILL ")),
        "a waitable zombie must not be force-killed"
    );
}

#[test]
fn idle_return_smoke_cancels_the_shutdown_timer_after_normal_exit() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let stop = smoke
        .split_once("process_group_has_live_members() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwait_for_pid_file_alive"))
        .map(|(body, _)| format!("process_group_has_live_members() {{{body}\n}}"))
        .expect("idle-return shutdown helpers");
    let root = unique_temp_dir("okp-idle-return-timer-cleanup");
    let stop_timeout = 3;
    let probe_timeout = stop_timeout + 12;
    let probe = format!(
        r#"set -euo pipefail
{stop}
OUT_DIR="$1"
STOP_TIMEOUT_SECONDS={stop_timeout}
X11_APP_CLEAR_WAITER=/bin/true
gdbus() {{ printf '(false,)\n'; }}
sleep() {{
  if [[ "$1" == "$STOP_TIMEOUT_SECONDS" ]]; then
    # Observe this exact watchdog PID and keep it live beyond the outer deadline.
    printf '%s\n' "$BASHPID" >"$OUT_DIR/watchdog.pid"
    exec sleep {watchdog_lifetime}
  fi
  command sleep "$@"
}}
app_pgid=""
trap 'if [[ -n "$app_pgid" ]]; then kill -KILL -- "-$app_pgid" 2>/dev/null || true; fi' EXIT
setsid bash -c '
  out="$1"
  shutdown() {{
    while [[ ! -s "$out/watchdog.pid" ]]; do sleep 0.02; done
    exit 0
  }}
  trap shutdown TERM
  printf "%s\n" "$BASHPID" >"$1/player.pid"
  while :; do sleep 0.02; done
' _ "$OUT_DIR" &
app_pid=$!
app_pgid=$app_pid
while [[ ! -s "$OUT_DIR/player.pid" ]]; do sleep 0.02; done
[[ "$(<"$OUT_DIR/player.pid")" == "$app_pid" ]]
kill -0 "$app_pid"
stop_app
watchdog_pid="$(<"$OUT_DIR/watchdog.pid")"
if kill -0 "$watchdog_pid" 2>/dev/null; then
  echo "Shutdown left watchdog $watchdog_pid alive" >&2
  kill "$watchdog_pid"
  exit 1
fi
"#,
        watchdog_lifetime = probe_timeout * 2
    );
    let output = std::process::Command::new("timeout")
        .args([
            "--kill-after=1s",
            &format!("{probe_timeout}s"),
            "bash",
            "-c",
            &probe,
            "_",
        ])
        .arg(root.path())
        .output()
        .expect("normal shutdown probe should run");
    assert!(
        output.status.success(),
        "normal shutdown should cancel its timer ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        fs::read_dir(root.path())
            .expect("shutdown evidence directory")
            .filter_map(Result::ok)
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .ends_with("-shutdown-timeout")),
        "normal shutdown must not retain a timeout marker"
    );
}

#[test]
fn idle_return_smoke_kills_descendants_of_a_timed_out_player() {
    let smoke = include_str!("../../../../scripts/smoke-linux-idle-return.sh");
    let stop = smoke
        .split_once("process_group_has_live_members() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nwait_for_pid_file_alive"))
        .map(|(body, _)| format!("process_group_has_live_members() {{{body}\n}}"))
        .expect("idle-return shutdown helpers");
    let root = unique_temp_dir("okp-idle-return-descendant-cleanup");
    let child_pid_file = root.path().join("child.pid");
    let probe = format!(
        r#"set -euo pipefail
{stop}
OUT_DIR={out}
mkdir -p "$OUT_DIR"
STOP_TIMEOUT_SECONDS=1
X11_APP_CLEAR_WAITER=/bin/true
setsid bash -c '
  trap "" TERM
  bash -c '\''trap "" TERM; printf "%s\\n" "$BASHPID" >"$1"; while :; do sleep 1; done'\'' _ "$1" &
  wait
' _ {child_pid_file} &
app_pid=$!
app_pgid=$app_pid
for _ in $(seq 1 50); do
  [[ -s {child_pid_file} ]] && break
  sleep 0.02
done
[[ -s {child_pid_file} ]]
stop_app
"#,
        out = root.path().display(),
        child_pid_file = child_pid_file.display()
    );
    let output = std::process::Command::new("timeout")
        .args(["--kill-after=1s", "7s", "bash", "-c", &probe])
        .output()
        .expect("descendant cleanup probe should run");
    assert_eq!(
        output.status.code(),
        Some(1),
        "the process-group timeout should fail closed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("did not exit within 1s after TERM"));
    let child_pid = fs::read_to_string(&child_pid_file)
        .expect("descendant PID should be recorded")
        .trim()
        .to_owned();
    let descendant_not_live = (0..50).any(|_| {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &child_pid])
            .output()
            .expect("descendant state probe should run");
        if output.status.success()
            && !String::from_utf8_lossy(&output.stdout)
                .trim_start()
                .starts_with('Z')
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
            false
        } else {
            true
        }
    });
    assert!(
        descendant_not_live,
        "a TERM-resistant descendant must not remain live after the timed-out player"
    );
}

#[test]
fn native_video_background_is_transparent_only_while_media_is_active() {
    let css = include_str!("css.rs");
    let bridge = include_str!("mpv_bridge.rs");

    assert!(css.contains(".okp-root.okp-native-video.has-active-video-plane"));
    assert!(css.contains("window.okp-player-window.okp-native-video.has-active-video-plane"));
    assert!(!css.contains("window.okp-player-window.okp-native-video,\n"));
    assert!(bridge.contains("sync_native_video_background(&window, &root_surface, has_media)"));
    assert!(bridge.contains("remove_css_class(\"has-active-video-plane\")"));
}

#[test]
fn apply_endfile_error_marks_current_local_source_failed() {
    // A fresh EndFile::Error for the current local file transitions the surface
    // to Failed and keeps the local source retryable.
    let path = PathBuf::from("/media/movie.mkv");
    let state = Rc::new(RefCell::new(PlayerState {
        current_file: Some(path.clone()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));

    apply_endfile_error(&state, 7, None, Some("/media/movie.mkv"), &[]);

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::local(path))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 7")
    );
}

#[test]
fn apply_endfile_error_drops_stale_error_for_a_superseded_source() {
    // URL A fails, then the user starts URL B before the next poll drains the
    // queue. A's stale EndFile::Error carries A's path; the current source is B,
    // so the error must not fail B or replace the card detail with A's reason.
    let state = Rc::new(RefCell::new(PlayerState {
        current_url: Some("https://example.com/b.m3u8".to_owned()),
        media_load_state: network_media::MediaLoadState::Loading,
        retry_load_source: Some(network_media::LoadFailureSource::url(
            "https://example.com/b.m3u8",
        )),
        ..PlayerState::default()
    }));

    apply_endfile_error(&state, 412, None, Some("https://example.com/a.m3u8"), &[]);

    let state = state.borrow();
    // The surface stays Loading for B and B's retry URL is untouched, so B's own
    // lifecycle (FileLoaded / its own EndFile) resolves it.
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Loading
    );
    assert!(state.last_load_diagnostic.is_none());
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::url(
            "https://example.com/b.m3u8"
        ))
    );
}

#[test]
fn apply_endfile_error_drops_ended_path_when_no_source_is_current() {
    // A close can clear the current source before a late EndFile::Error is
    // drained. If the event still names a path, it is stale and must not reopen
    // the failed surface after the player returned to idle.
    let state = Rc::new(RefCell::new(PlayerState {
        media_load_state: network_media::MediaLoadState::Idle,
        ..PlayerState::default()
    }));

    apply_endfile_error(&state, 7, None, Some("/media/movie.mkv"), &[]);

    let state = state.borrow();
    assert_eq!(state.media_load_state, network_media::MediaLoadState::Idle);
    assert!(state.retry_load_source.is_none());
    assert!(state.last_load_diagnostic.is_none());
}

#[test]
fn apply_endfile_error_drops_missing_ended_path_when_no_source_is_current() {
    // mpv can omit the path on a late EndFile::Error. Once the player has no
    // current source, the missing path must not reopen a failed surface with no
    // retryable source.
    let state = Rc::new(RefCell::new(PlayerState {
        media_load_state: network_media::MediaLoadState::Idle,
        ..PlayerState::default()
    }));

    apply_endfile_error(&state, 7, None, None, &[]);

    let state = state.borrow();
    assert_eq!(state.media_load_state, network_media::MediaLoadState::Idle);
    assert!(state.retry_load_source.is_none());
    assert!(state.last_load_diagnostic.is_none());
}

#[test]
fn apply_endfile_error_falls_back_to_applying_when_path_is_missing() {
    // A missing path tag (mpv reported nothing to compare) falls back to applying
    // so the helper never under-reports a genuine failure just because the tag was
    // missing.
    let state = Rc::new(RefCell::new(PlayerState {
        current_url: Some("https://example.com/live.m3u8".to_owned()),
        media_load_state: network_media::MediaLoadState::Loading,
        ..PlayerState::default()
    }));

    apply_endfile_error(&state, 412, None, None, &[]);

    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    assert_eq!(
        state.retry_load_source.as_ref(),
        Some(&network_media::LoadFailureSource::url(
            "https://example.com/live.m3u8"
        ))
    );
    assert_eq!(
        state
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error 412")
    );
}

#[test]
fn pathless_endfile_from_superseded_source_does_not_credit_current_source() {
    let root = tempfile::tempdir().expect("temporary history directory");
    let history_path = root.path().join("history.json");
    let source_a = root.path().join("a.mkv");
    let source_b = root.path().join("b.mkv");
    fs::write(&source_a, []).expect("source a placeholder");
    fs::write(&source_b, []).expect("source b placeholder");
    let item_b = PlaylistItem::Local(source_b.clone());
    let progress_events = Rc::new(RefCell::new(Vec::new()));

    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(history_path),
        progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
            progress_events.clone(),
        )),
        ..PlayerState::default()
    }));

    // Give B an existing resume point in History before the switch.
    remember_loaded_media_source(&state, source_b.clone());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    record_progress_sample(
        &mut state.borrow_mut(),
        &item_b,
        &PlaybackState {
            time_pos: Some(45.0),
            duration: Some(300.0),
            ..PlaybackState::default()
        },
        history::PlaybackPreferences::default(),
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
    );
    progress_events.borrow_mut().clear();
    assert_eq!(
        state.borrow().history.resume_position_for_source(&item_b),
        Some(45.0)
    );

    // Open A (entry 1), then switch to B (entry 2) while A's pathless EndFile /
    // DecoderWarning is still queued.
    remember_loaded_media_source(&state, source_a);
    state.borrow_mut().current_engine_entry = Some(1);
    remember_loaded_media_source(&state, source_b);
    state.borrow_mut().current_engine_entry = Some(2);
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Loading
    );
    assert!(is_stale_engine_entry(&state, Some(1)));

    // Drain A's pathless EOF completion, EOF codec failure, error, and decoder
    // warning against B while B is Loading.
    let codec_messages = vec![
        "Failed to initialize a decoder for codec 'hevc'.".to_owned(),
        "Video: no video".to_owned(),
    ];
    finish_current_progress(&state, Some(1), None, Some(120.0));
    let eof_failed = apply_endfile_eof_diagnostic(&state, Some(1), None, &codec_messages);
    apply_endfile_error(&state, -13, Some(1), None, &[]);
    let notice = runtime_decoder_notice(&state, Some(1), None, &codec_messages);

    assert!(
        !eof_failed,
        "stale pathless EndFile EOF codec failure from A must not fail B"
    );
    assert_eq!(
        state.borrow().history.resume_position_for_source(&item_b),
        Some(45.0),
        "stale pathless EndFile from A must not erase B's resume point"
    );
    assert!(
        progress_events.borrow().is_empty(),
        "stale pathless EndFile from A must not report completion for B"
    );
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Loading,
        "stale pathless EndFile::Error from A must not fail B"
    );
    assert!(
        state.borrow().last_load_diagnostic.is_none(),
        "stale pathless EndFile::Error from A must not attach a diagnostic to B"
    );
    assert!(
        notice.is_none(),
        "stale pathless DecoderWarning from A must not surface against B"
    );

    // Even after B finishes loading and History actively follows B, a late
    // pathless EndFile from A (entry 1) must still not erase B's resume point.
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    finish_current_progress(&state, Some(1), None, Some(120.0));
    assert_eq!(
        state.borrow().history.resume_position_for_source(&item_b),
        Some(45.0),
        "stale pathless EndFile from A must not erase B's resume point after B is Playing"
    );
    assert!(
        progress_events.borrow().is_empty(),
        "stale pathless EndFile from A must not emit completion for B after B is Playing"
    );
}

#[test]
fn pathless_endfile_for_current_source_is_handled_normally() {
    let root = tempfile::tempdir().expect("temporary history directory");
    let history_path = root.path().join("history.json");
    let source_b = root.path().join("b.mkv");
    fs::write(&source_b, []).expect("source b placeholder");
    let item_b = PlaylistItem::Local(source_b.clone());
    let progress_events = Rc::new(RefCell::new(Vec::new()));

    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(history_path),
        progress_reporter: progress_report::ProgressReporter::new(RecordingProgressSink(
            progress_events.clone(),
        )),
        ..PlayerState::default()
    }));

    remember_loaded_media_source(&state, source_b.clone());
    state.borrow_mut().current_engine_entry = Some(2);
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    record_progress_sample(
        &mut state.borrow_mut(),
        &item_b,
        &PlaybackState {
            time_pos: Some(45.0),
            duration: Some(300.0),
            ..PlaybackState::default()
        },
        history::PlaybackPreferences::default(),
        false,
        okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
    );
    progress_events.borrow_mut().clear();

    assert!(!is_stale_engine_entry(&state, Some(2)));

    // Negative control: genuine pathless events for the active entry (2) still apply.
    let codec_messages = vec![
        "Failed to initialize a decoder for codec 'hevc'.".to_owned(),
        "Video: no video".to_owned(),
    ];
    let notice = runtime_decoder_notice(&state, Some(2), None, &codec_messages);
    assert!(
        notice.is_some(),
        "genuine pathless DecoderWarning for current entry must still surface"
    );

    finish_current_progress(&state, Some(2), None, Some(300.0));
    assert!(
        state
            .borrow()
            .history
            .resume_position_for_source(&item_b)
            .is_none(),
        "genuine pathless EndFile EOF for current entry must finish B's resume point"
    );
    assert!(
        progress_events
            .borrow()
            .iter()
            .any(|event| matches!(event, progress_report::ProgressEvent::Watched(_))),
        "genuine pathless EndFile EOF for current entry must emit Watched"
    );

    apply_endfile_error(&state, -13, Some(2), None, &[]);
    assert_eq!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed,
        "genuine pathless EndFile::Error for current entry must fail B"
    );
    assert_eq!(
        state
            .borrow()
            .last_load_diagnostic
            .as_ref()
            .map(|diagnostic| diagnostic.detail.as_str()),
        Some("libmpv error -13")
    );
}

#[test]
fn clear_loaded_media_resets_load_state_surface() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    set_load_failure(
        &state,
        "https://example.com/live.m3u8".to_owned(),
        "libmpv error 412".to_owned(),
    );

    clear_loaded_media_state(&state);

    let state = state.borrow();
    assert_eq!(state.media_load_state, network_media::MediaLoadState::Idle);
    assert!(state.retry_load_source.is_none());
    assert!(state.last_load_diagnostic.is_none());
}

#[test]
fn load_failure_actions_offer_retry_open_another_and_copy_details() {
    // The ordered action row the failure card renders is the contract from the
    // core model — Retry first, Open another second, Copy details last.
    let labels: Vec<&'static str> = network_media::LOAD_FAILURE_ACTIONS
        .iter()
        .copied()
        .map(network_media::LoadFailureAction::label)
        .collect();
    assert_eq!(labels, ["Retry", "Open another", "Copy details"]);
}

#[test]
fn failure_detail_keeps_url_and_reason_out_of_primary_logs() {
    // The Copy details action writes a short summary, never raw internal logs.
    let source = network_media::LoadFailureSource::url("https://example.com/live.m3u8");
    assert_eq!(
        network_media::failure_detail(&source, "libmpv error 412"),
        "OK Player could not open the stream.\nURL: https://example.com/live.m3u8\nReason: libmpv error 412"
    );
    // An empty reason is omitted so a transient failure still copies a clean line.
    assert_eq!(
        network_media::failure_detail(&source, ""),
        "OK Player could not open the stream.\nURL: https://example.com/live.m3u8"
    );

    let source = network_media::LoadFailureSource::local("/media/movie.mkv");
    assert_eq!(
        network_media::failure_detail(&source, "libmpv error 7"),
        "OK Player could not open the media.\nPath: /media/movie.mkv\nReason: libmpv error 7"
    );
}

#[test]
fn video_double_click_fullscreen_contract_covers_each_gesture_state() {
    use fullscreen_toggle::{FullscreenAction, FullscreenToggle};
    use video_click::Intent;

    // The press count still classifies a release the same way.
    assert_eq!(video_click::release_intent(1), Intent::SchedulePlayPause);
    assert_eq!(
        video_click::release_intent(2),
        Intent::CancelPlayPauseAndToggleFullscreen
    );

    // A single click toggles play/pause at once instead of waiting out the
    // double-click interval (#1182) and never toggles fullscreen.
    let mut arbiter = video_click::ClickArbiter::new();
    assert_eq!(
        arbiter.release(1, Some(1)),
        video_click::ClickAction::TogglePlayPause
    );

    // The second click of a double-click undoes that toggle, so playback ends
    // where it was, and toggles fullscreen.
    assert_eq!(
        arbiter.release(2, Some(1)),
        video_click::ClickAction::UndoPlayPauseAndToggleFullscreen
    );

    // A slow double click — two releases beyond the platform double-click window —
    // arrives as two independent single clicks (two play/pause), not a fullscreen
    // toggle. Both are honoured; neither is silently dropped.
    assert_eq!(
        arbiter.release(1, Some(1)),
        video_click::ClickAction::TogglePlayPause
    );
    assert_eq!(
        arbiter.release(1, Some(1)),
        video_click::ClickAction::TogglePlayPause
    );

    // A click that became a window drag is never undone by the next release.
    arbiter.cancel();
    assert_eq!(
        arbiter.release(2, Some(1)),
        video_click::ClickAction::ToggleFullscreen
    );

    // A stationary double-click press stays under the move threshold, so the
    // second click still reaches the toggle instead of starting a window move.
    assert!(!video_click::drag_exceeds_move_threshold(0.0, 0.0, 6.0));
    assert!(video_click::drag_exceeds_move_threshold(6.0, 0.0, 6.0));

    // Entering and leaving fullscreen is decided from the eagerly-flipped intent,
    // so repeated double-clicks alternate even when the compositor's own state
    // has not caught up between them.
    let mut toggle = FullscreenToggle::new(false);
    assert_eq!(toggle.toggle(), FullscreenAction::Enter);
    assert_eq!(toggle.toggle(), FullscreenAction::Leave);

    // The compositor then acknowledges the *enter* — the older of the two
    // requests. It reports an intermediate step, so it must neither settle the
    // transition nor roll the intent back over the user's newer leave.
    toggle.observe(true);
    assert!(toggle.transition_pending());
    assert!(!toggle.intended());

    // Once the leave is acknowledged too, the intent is settled and windowed, so
    // the next double-click enters rather than repeating the leave.
    toggle.observe(false);
    assert!(!toggle.transition_pending());
    assert_eq!(toggle.toggle(), FullscreenAction::Enter);
}

#[test]
fn video_click_source_tracks_open_and_closed_media() {
    let mut state = PlayerState {
        source_generation: 7,
        current_file: Some(PathBuf::from("movie.mkv")),
        ..PlayerState::default()
    };
    assert_eq!(video_click_source(&state), Some(7));
    state.current_file = None;
    assert_eq!(video_click_source(&state), None);
    state.source_generation += 1;
    state.current_url = Some("https://example.com/video".to_owned());
    assert_eq!(video_click_source(&state), Some(8));
}

#[test]
fn fullscreen_toggle_wiring_decides_from_intent_not_the_lagging_platform_state() {
    // The double-click path routes through the click arbiter, undoing the
    // first click's play/pause toggle before toggling fullscreen.
    let mpv_bridge = include_str!("mpv_bridge.rs");
    assert!(mpv_bridge.contains("toggle_fullscreen(&click_window, &click_state)"));

    // The toggle resolves Enter/Leave from the eagerly flipped intent rather
    // than the compositor's lagging `is_fullscreen`, and the `fullscreened`
    // notify reconciles it so an Escape or window-manager exit keeps the next
    // double-click honest.
    let mut wiring = fullscreen_toggle::FullscreenToggle::new(false);
    assert_eq!(wiring.toggle(), fullscreen_toggle::FullscreenAction::Enter);
    wiring.observe(false);
    assert_eq!(wiring.toggle(), fullscreen_toggle::FullscreenAction::Enter);

    // The compact drag still promotes to a window move only past the shared
    // threshold, so a stationary double-click there never starts a move.
    let compact = include_str!("compact_mode.rs");
    assert!(compact.contains("video_click::drag_exceeds_move_threshold(offset_x, offset_y, 6.0)"));
    assert!(compact.contains("begin_native_window_move_from_drag(gesture, &drag_window)"));
    assert!(!compact.contains("gesture.bounding_box_center()"));
    assert!(compact.contains("drag.connect_drag_begin"));
    assert!(compact.contains("drag.connect_cancel"));

    // Compact mode owns its own drag-to-move, and the normal path returns early
    // while compact is active, so it must arm the shared click suppressor
    // itself. On Wayland nothing else stops the release: the handoff
    // deliberately does not claim the gesture, so an unsuppressed release
    // reaches the video click handler and toggles play/pause after a move.
    let compact_drag = compact
        .split("drag.connect_drag_update(")
        .nth(1)
        .and_then(|tail| tail.split("drag.connect_drag_end").next())
        .expect("compact drag update handler");
    let arm = compact_drag
        .find("update_suppression.set(true)")
        .expect("compact drag arms the shared click suppressor");
    let handoff = compact_drag
        .find("begin_native_window_move_from_drag(")
        .expect("compact native move handoff");
    assert!(
        arm < handoff,
        "arm the suppressor before the handoff so a compositor-owned move cannot race the release"
    );
    assert!(
        compact_drag.contains("update_suppression.set(false)"),
        "a refused handoff must release the suppressor, or the next real click is swallowed"
    );
    let window_src = include_str!("window.rs");
    let compact_wiring = window_src
        .split("connect_compact_video_interactions(")
        .nth(1)
        .and_then(|tail| tail.split(");").next())
        .expect("compact interaction wiring");
    assert!(
        compact_wiring.contains("suppress_video_click"),
        "compact mode must receive the same suppressor the normal click path clears"
    );
}

#[test]
fn settings_and_about_open_path_does_not_block_on_metadata_probes() {
    // The synchronous activation path must not call the expensive metadata probes
    // that previously stalled the first mapped frame of the Settings window.
    let settings_window = include_str!("settings_window.rs");
    let about = include_str!("about.rs");
    let updates = include_str!("updates.rs");

    for probe in [
        "pkg_config_version",
        "ffmpeg_version",
        "linux_os_label",
        "detect_process_install_kind",
    ] {
        assert!(
            !settings_window.contains(probe),
            "settings_window.rs must not call {probe} synchronously"
        );
    }

    // Expensive metadata is captured in a dedicated async helper and dispatched from
    // a background thread so the UI maps before the probes resolve.
    assert!(
        about.contains("AboutDeferredFields"),
        "about.rs must have a deferred metadata struct"
    );
    assert!(
        about.contains("std::thread::spawn"),
        "about.rs must spawn the deferred capture"
    );
    assert!(
        about.contains("AboutDeferredFields::capture()"),
        "about.rs must capture deferred metadata via the helper"
    );
    assert!(
        about.contains("capture_cheap"),
        "about.rs must use the cheap synchronous snapshot for the first frame"
    );

    // The install kind costs a package-manager query, so the Updates page
    // resolves it off the main thread just like the About probes.
    let updates_after_spawn = updates
        .split("std::thread::spawn")
        .nth(1)
        .expect("updates.rs spawns a thread for the install-kind probe");
    assert!(
        updates_after_spawn.contains("install_kind()"),
        "updates.rs must resolve the install kind in a background thread"
    );
}

#[test]
fn settings_first_map_builds_only_the_requested_page() {
    let source = include_str!("settings_window.rs");
    let open_path = source
        .split_once("pub(crate) fn open_settings_window(")
        .expect("Settings entry point")
        .1
        .split_once("pub(crate) fn apply_settings_window_theme(")
        .expect("theme helper follows Settings entry point")
        .0;

    assert_eq!(
        open_path
            .matches("ensure_page(&stack, initial_page)")
            .count(),
        1
    );
    for eager_page_constructor in [
        "settings_about_section(",
        "settings_appearance_section(",
        "settings_advanced_page(",
        "settings_updates_page(",
        "settings_subtitles_page(",
        "settings_audio_page(",
        "settings_shortcuts_section(",
        "settings_integration_section(",
    ] {
        assert!(
            !open_path.contains(eager_page_constructor),
            "the synchronous window entry point must not eagerly call {eager_page_constructor}"
        );
    }

    let builder = source
        .split_once("impl SettingsPageBuilder {")
        .expect("lazy Settings page builder")
        .1
        .split_once("pub(crate) fn open_settings_window(")
        .expect("entry point follows lazy page builder")
        .0;
    assert!(builder.contains("stack.child_by_name(page.id()).is_some()"));
    assert!(builder.contains("Some(page.id())"));
}

// --- Toast behaviour that needs a real display -------------------------------------------------
//
// GTK cannot initialize without a display server, so these are `#[ignore]`d in the plain
// workspace run and driven by `scripts/smoke-linux-toast-behaviour.sh` under Xvfb. GTK may only
// ever be initialized from one thread per process, while the test harness gives every test its
// own thread, so all GTK work is funnelled onto one dedicated thread.

static GTK_TEST_THREAD: OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();

pub(crate) fn on_gtk_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let jobs = GTK_TEST_THREAD.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::spawn(move || {
            gtk::init().expect("GTK failed to initialize on the test display");
            for job in receiver {
                job();
            }
        });
        sender
    });
    let (done, result) = mpsc::channel();
    jobs.send(Box::new(move || {
        let _ = done.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
    }))
    .expect("the GTK test thread accepts work");
    match result.recv().expect(
        "the GTK test thread died; these tests need a display server \
         (run scripts/smoke-linux-toast-behaviour.sh)",
    ) {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn companion_frames_leave_the_content_clickable_and_reserve_wayland_shadows() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        for kind in [
            CompanionWindowKind::Settings,
            CompanionWindowKind::MediaInfo,
        ] {
            match kind {
                CompanionWindowKind::Settings => {
                    open_settings_window(&parent, Rc::clone(&state), Rc::clone(&toast));
                }
                CompanionWindowKind::MediaInfo => {
                    let sheet = media_info_sheet(&media_info_preview_sample(), None);
                    show_media_info_window(&parent, &state, &sheet, Rc::clone(&toast));
                }
            }
            settle_main_loop(20);
            let window = existing_companion_window(&state, kind).unwrap();
            let surface = window.surface().unwrap();
            let content = window.child().unwrap();
            let lines = descendants_with_class(&content, "okp-window-outline");
            assert_eq!(lines.len(), 1, "{kind:?} needs one visible frame");
            let line = &lines[0];
            // Mutter may maximize either companion on a small display.
            // Its frame should only be drawn after returning to windowed mode.
            if window.is_maximized() {
                let maximized = gtk::Snapshot::new();
                content.snapshot_child(line, &maximized);
                assert!(maximized.to_node().is_none());
                window.unmaximize();
                for _ in 0..50 {
                    settle_main_loop(4);
                    if !window.is_maximized() {
                        break;
                    }
                }
                assert!(!window.is_maximized());
                settle_main_loop(10);
            }
            assert!(line.is_mapped() && !line.can_target());
            assert_eq!(
                (line.width(), line.height()),
                (content.width(), content.height())
            );
            let snapshot = gtk::Snapshot::new();
            content.snapshot_child(line, &snapshot);
            assert!(snapshot.to_node().is_some(), "empty outline on {kind:?}");
            let width = f64::from(content.width());
            for (x, cursor) in [(9.0, "nw-resize"), (width - 9.0, "ne-resize")] {
                let corner = content.pick(x, 9.0, gtk::PickFlags::DEFAULT).unwrap();
                assert_eq!(
                    corner.cursor().and_then(|c| c.name()).as_deref(),
                    Some(cursor),
                    "{kind:?} at ({x}, 9)"
                );
            }
            if kind == CompanionWindowKind::Settings {
                let close = content
                    .pick(width - 25.0, 21.0, gtk::PickFlags::DEFAULT)
                    .unwrap();
                assert!(
                    close.is::<gtk::Button>()
                        || close.ancestor(gtk::Button::static_type()).is_some()
                );
            }
            if is_wayland_display(surface.display().type_().name()) {
                assert!(
                    surface.width() > content.width() && surface.height() > content.height(),
                    "no room for {kind:?} shadow"
                );
                assert!(window.titlebar().is_some_and(|bar| !bar.is_visible()));
            }
            window.destroy();
        }
        parent.destroy();
    });
}

/// Hyprland marks every toplevel, floating ones included, as maximized with tiled edges.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn windows_over_the_player_keep_their_outline_on_hyprland() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            ..PlayerState::default()
        }));
        open_settings_window(&parent, Rc::clone(&state), Rc::new(StatusToast::new()));
        settle_main_loop(20);
        let window = existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();
        let content = window.child().unwrap();
        let line = descendants_with_class(&content, "okp-window-outline").remove(0);
        let drawn = || {
            settle_main_loop(4);
            let snapshot = gtk::Snapshot::new();
            content.snapshot_child(&line, &snapshot);
            snapshot.to_node().is_some()
        };
        window.add_css_class("maximized");
        assert!(!drawn(), "a maximized window needs no outline");
        window.add_css_class("tiled-top");
        for (theme, other) in [("is-light", "is-dark"), ("is-dark", "is-light")] {
            window.add_css_class(theme);
            window.remove_css_class(other);
            assert!(drawn(), "{theme} Settings lost its outline");
        }
        window.add_css_class("fullscreen");
        assert!(!drawn(), "a fullscreen window needs no outline");
        window.destroy();
        parent.destroy();

        let dialog = gtk::Window::new();
        dialog.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        window_frame::command(&dialog);
        dialog.add_css_class("maximized");
        dialog.present();
        // Widget coordinates start inside the border, so it lies at negative ones.
        let border = || {
            settle_main_loop(10);
            -dialog.compute_bounds(&dialog).unwrap().x()
        };
        assert_eq!(border(), 0.0, "a maximized dialog needs no border");
        dialog.add_css_class("tiled-top");
        assert_eq!(border(), 1.0, "the dialog lost its border");
        dialog.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn resize_handles_pick_corners_before_edges_and_preserve_nearby_controls() {
    on_gtk_thread(|| {
        let _stylesheet = AppStylesheet::install();
        let window = gtk::ApplicationWindow::builder().decorated(false).build();
        let root = gtk::Overlay::new();
        window.add_css_class("okp-player-window");
        root.add_css_class("okp-root");
        root.set_child(Some(&gtk::DrawingArea::new()));
        let close = gtk::Button::new();
        close.set_size_request(46, 42);
        close.set_halign(gtk::Align::End);
        close.set_valign(gtk::Align::Start);
        root.add_overlay(&close);
        let settings = gtk::Button::new();
        settings.set_size_request(40, 36);
        settings.set_halign(gtk::Align::End);
        settings.set_valign(gtk::Align::End);
        root.add_overlay(&settings);
        let handles = build_player_resize_handles(&window, &AspectResizeState::new());
        install_resize_frame(&window, &root, &handles);
        window.set_default_size(640, 360);
        window.present();
        let context = glib::MainContext::default();
        for _ in 0..20 {
            while context.pending() {
                context.iteration(false);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let (w, h) = (root.width(), root.height());
        let pick = |x, y| {
            window
                .pick(f64::from(x), f64::from(y), gtk::PickFlags::DEFAULT)
                .expect("a hit in the window")
        };
        for (x, y, cursor) in [
            (2, 2, "nwse-resize"),
            (w - 3, h - 3, "nwse-resize"),
            (5, 5, "nwse-resize"),
            (25, 25, "nwse-resize"),
            (25, 2, "nwse-resize"),
            (w - 6, 22, "nesw-resize"),
            (22, h - 6, "nesw-resize"),
            (w - 25, h - 6, "nwse-resize"),
            (26, 9, "ns-resize"),
            (w / 2, h - 10, "ns-resize"),
            (9, h / 2, "ew-resize"),
            (w - 10, h / 2, "ew-resize"),
        ] {
            let target = pick(x, y);
            let name = target.cursor().and_then(|cursor| cursor.name());
            assert_eq!(name.as_deref(), Some(cursor), "at ({x}, {y})");
        }
        for (x, y, button) in [(w - 23, 21, close), (w - 20, h - 18, settings)] {
            let target = pick(x, y);
            assert!(target == button || target.is_ancestor(&button));
        }
        assert!(!pick(10, 42).has_css_class("okp-resize-handle"));
        assert!(!pick(26, 26).has_css_class("okp-resize-handle"));
        window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn closed_side_panel_does_not_intercept_an_underlying_action() {
    fn wait_for_gtk_state(
        context: &glib::MainContext,
        timeout: Duration,
        label: &str,
        mut condition: impl FnMut() -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            while context.pending() {
                context.iteration(false);
            }
            if condition() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out after {timeout:?} waiting for {label}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    on_gtk_thread(|| {
        let history_action = gtk::Button::with_label("History actions");
        history_action.set_hexpand(true);
        history_action.set_vexpand(true);

        let panel_action = gtk::Button::with_label("Side panel action");
        panel_action.set_size_request(SIDE_PANEL_WIDTH, 120);
        let panel_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panel_content.set_width_request(SIDE_PANEL_WIDTH);
        panel_content.append(&panel_action);

        let fade_revealer = gtk::Revealer::new();
        fade_revealer.set_transition_duration(SIDE_PANEL_TRANSITION_MS);
        fade_revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        fade_revealer.set_child(Some(&panel_content));

        let panel_revealer = gtk::Revealer::new();
        panel_revealer.set_halign(gtk::Align::End);
        panel_revealer.set_valign(gtk::Align::Fill);
        panel_revealer.set_transition_duration(SIDE_PANEL_TRANSITION_MS);
        panel_revealer.set_transition_type(gtk::RevealerTransitionType::SlideRight);
        panel_revealer.set_child(Some(&fade_revealer));

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&history_action));
        overlay.add_overlay(&panel_revealer);

        let window = gtk::Window::new();
        window.set_default_size(1120, 680);
        window.set_child(Some(&overlay));
        window.present();

        let context = glib::MainContext::default();
        let max_transition_ms = u64::from(
            panel_revealer
                .transition_duration()
                .max(fade_revealer.transition_duration()),
        );
        let state_timeout = Duration::from_millis(max_transition_ms.saturating_mul(4).max(2_000));

        wait_for_gtk_state(
            &context,
            state_timeout,
            "side-panel window to map and allocate",
            || {
                window.is_mapped()
                    && overlay.is_mapped()
                    && overlay.allocated_width() >= SIDE_PANEL_WIDTH
                    && overlay.allocated_height() >= 120
                    && history_action.is_mapped()
                    && history_action.allocated_width() >= SIDE_PANEL_WIDTH
                    && history_action.allocated_height() >= 120
                    && panel_revealer.is_child_revealed() == panel_revealer.reveals_child()
                    && fade_revealer.is_child_revealed() == fade_revealer.reveals_child()
            },
        );

        let toggle = gtk::Button::new();
        let user_visible = Rc::new(Cell::new(false));
        let pinned = Rc::new(Cell::new(false));
        let chrome = ChromeVisibility::new();
        // Showing playback controls must respect the closed panel's sensitivity.
        chrome.add_linked_revealer(&panel_revealer);
        set_side_panel_user_visible(
            &panel_revealer,
            &fade_revealer,
            &toggle,
            &user_visible,
            &pinned,
            &chrome,
            true,
        );
        wait_for_gtk_state(
            &context,
            state_timeout,
            "open side-panel revealers and allocation to settle",
            || {
                panel_revealer.reveals_child()
                    && panel_revealer.is_child_revealed()
                    && fade_revealer.reveals_child()
                    && fade_revealer.is_child_revealed()
                    && panel_action.is_mapped()
                    && panel_action.allocated_width() >= SIDE_PANEL_WIDTH
                    && panel_action.allocated_height() >= 120
            },
        );

        let point_x = f64::from(overlay.allocated_width() - SIDE_PANEL_WIDTH / 2);
        let point_y = 60.0;
        let picked = overlay
            .pick(point_x, point_y, gtk::PickFlags::DEFAULT)
            .expect("open side panel should own its action point");
        assert!(
            picked == panel_action.clone().upcast::<gtk::Widget>()
                || picked.is_ancestor(&panel_action),
            "open side panel should be pointer-targetable, picked {picked:?}"
        );

        set_side_panel_user_visible(
            &panel_revealer,
            &fade_revealer,
            &toggle,
            &user_visible,
            &pinned,
            &chrome,
            false,
        );

        chrome.show_persistently();
        wait_for_gtk_state(
            &context,
            state_timeout,
            "closed side-panel revealers to settle",
            || {
                panel_revealer.is_child_revealed() == panel_revealer.reveals_child()
                    && fade_revealer.is_child_revealed() == fade_revealer.reveals_child()
            },
        );
        assert!(!panel_revealer.reveals_child());
        assert!(!panel_revealer.is_child_revealed());
        assert!(!panel_revealer.can_target());
        assert!(!fade_revealer.reveals_child());
        assert!(!fade_revealer.is_child_revealed());
        assert!(!user_visible.get());

        let picked = overlay
            .pick(point_x, point_y, gtk::PickFlags::DEFAULT)
            .expect("the underlying action should remain targetable");
        assert!(
            picked == history_action.clone().upcast::<gtk::Widget>()
                || picked.is_ancestor(&history_action),
            "closed side panel must pass pointer targeting through to the underlying action, picked {picked:?}"
        );
        assert!(
            !panel_action.is_sensitive(),
            "closing the panel must disable input for every descendant"
        );
        assert!(
            history_action.is_sensitive(),
            "closing the panel must not disable the underlying action"
        );

        window.close();
        wait_for_gtk_state(
            &context,
            state_timeout,
            "side-panel window to unmap after close",
            || !window.is_mapped(),
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_long_saved_path_cannot_widen_the_toast_labels() {
    on_gtk_thread(|| {
        let toast = StatusToast::new();
        let long_component = "long-scene-name-".repeat(24);
        let path = PathBuf::from("/screens").join(format!("{long_component}.png"));

        toast.show_saved_screenshot(&path);

        let (_, bounded_width, _, _) = toast.path_label.measure(gtk::Orientation::Horizontal, -1);
        let unbounded = gtk::Label::new(Some(&toast_display_path(&path)));
        let (_, full_width, _, _) = unbounded.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            bounded_width < full_width / 2,
            "the path label must ellipsize instead of growing with the path: \
             bounded {bounded_width}px, unbounded {full_width}px"
        );

        // The message label carries a Pango bound matching the Rust text cap, so a message that
        // somehow bypassed `bounded_toast_message` still could not stretch the toast over the
        // video.
        assert_eq!(toast.label.ellipsize(), pango::EllipsizeMode::Middle);
        assert_eq!(
            toast.label.max_width_chars(),
            i32::try_from(TOAST_MESSAGE_MAX_CHARS).expect("toast budget fits an i32")
        );
    });
}

/// A Continue-watching row with caller-chosen text and nothing else remarkable about it.
pub(crate) fn recents_fixture_item(title: &str, location: &str) -> HistoryItem {
    HistoryItem {
        path: format!("/media/{title}.mkv"),
        title: title.to_owned(),
        location: location.to_owned(),
        position: 900.0,
        duration: 5400.0,
        progress: 0.16,
        state_kind: HistoryStateKind::Progress,
        state_label: "75m left".to_owned(),
        updated_at_unix: 1_700_000_000,
        poster_path: None,
        poster_modified: None,
    }
}

#[test]
fn history_reopen_uses_the_persisted_source_route() {
    let original_url = "https://example.com/watch?v=stable-id&token=required%2Fvalue#chapter";
    let state = Rc::new(RefCell::new(PlayerState::default()));

    assert!(load_history_source(
        &state,
        PlaylistItem::Url(original_url.to_owned()),
    ));
    {
        let state = state.borrow();
        assert_eq!(state.current_url.as_deref(), Some(original_url));
        assert!(state.current_file.is_none());
        assert_eq!(
            state.retry_load_source,
            Some(network_media::LoadFailureSource::url(original_url))
        );
    }

    let root = tempfile::tempdir().expect("temporary local-media directory");
    let local_path = root.path().join("local-regression.mkv");
    std::fs::write(&local_path, b"fixture").expect("local media fixture");
    assert!(load_history_source(
        &state,
        PlaylistItem::Local(local_path.clone()),
    ));
    let state = state.borrow();
    assert_eq!(state.current_file, Some(local_path));
    assert!(state.current_url.is_none());
}

#[test]
fn url_poster_waits_for_the_current_sources_first_presentable_frame() {
    let root = tempfile::tempdir().unwrap();
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    }));
    let previous = "https://x.com/example/status/1";
    let current = "https://www.youtube.com/watch?v=current";
    remember_loaded_url(&state, current.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    assert_eq!(
        state.borrow().history.search("").len(),
        1,
        "FileLoaded still records History"
    );
    assert!(
        !may_capture_url_poster(&state.borrow()),
        "FileLoaded must not capture the prior decoded frame"
    );
    record_ready_url_poster(&state, Some(previous));
    record_ready_url_poster(&state, None);
    assert!(
        !may_capture_url_poster(&state.borrow()),
        "an old or unbound restart must not authorize capture"
    );
    set_private_session(&mut state.borrow_mut(), true);
    record_ready_url_poster(&state, Some(current));
    assert!(!may_capture_url_poster(&state.borrow()));
    // History stays silent about a playback that was private until the next open, and so
    // does its poster.
    set_private_session(&mut state.borrow_mut(), false);
    record_ready_url_poster(&state, Some(current));
    assert!(!may_capture_url_poster(&state.borrow()));
    state.borrow_mut().history.begin_source_open(
        &PlaylistItem::Url(current.to_owned()),
        okp_core::history::HistoryOpenIntent::Explicit,
    );
    remember_loaded_url(&state, current.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    assert!(!may_capture_url_poster(&state.borrow()));
    record_ready_url_poster(&state, Some(current));
    assert!(may_capture_url_poster(&state.borrow()));
}

#[test]
fn a_direct_play_film_leaves_no_poster_as_it_leaves_no_entry() {
    let root = tempfile::tempdir().unwrap();
    let film = "okpjellyfin://00000000-0000-4000-8000-000000000802";
    for (url, kept) in [(film, false), ("https://example.com/film.mp4", true)] {
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        remember_loaded_url(&state, url.to_owned());
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        history_media_loaded(&state);
        record_ready_url_poster(&state, Some(url));
        assert_eq!(state.borrow().history.search("").len(), usize::from(kept));
        assert_eq!(may_capture_url_poster(&state.borrow()), kept, "{url}");
    }
}

#[test]
fn x_load_keeps_the_original_page_url_as_history_identity() {
    let original_url =
        "https://x.com/0xCodez/status/2095987472328958435/video/1?source=history#scene";
    let root = tempfile::tempdir().expect("temporary history directory");
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    }));

    load_media_url(&state, original_url.to_owned());

    {
        let mut state = state.borrow_mut();
        assert_eq!(state.current_url.as_deref(), Some(original_url));
        assert_eq!(
            state.playlist.list().items(),
            &[PlaylistItem::Url(original_url.to_owned())]
        );
        assert_eq!(
            state.retry_load_source,
            Some(network_media::LoadFailureSource::url(original_url))
        );
        state.media_load_state = network_media::MediaLoadState::Playing;
    }
    history_media_loaded(&state);

    let rows = state.borrow().history.search("");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source(), PlaylistItem::Url(original_url.to_owned()));
}

#[test]
fn history_keeps_the_resolved_page_title_without_engine_metadata() {
    let root = tempfile::tempdir().unwrap();
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    }));
    let page = "https://example.com/watch/fixture";

    load_media_url(&state, format!("{page}?t=4"));
    {
        let mut state = state.borrow_mut();
        state.resolved_url_title = Some("Resolved fixture".to_owned());
        state.media_load_state = network_media::MediaLoadState::Playing;
    }
    history_media_loaded(&state);

    // Reopening the same page without a metadata result must preserve its title.
    load_media_url(&state, format!("{page}#t=6"));
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    {
        let rows = state.borrow().history.search("");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source(), PlaylistItem::Url(page.to_owned()));
        assert_eq!(rows[0].title, "Resolved fixture");
    }

    let other_page = "https://example.com/watch/other";
    load_media_url(&state, other_page.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    let rows = state.borrow().history.search("other");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "other");
}

#[test]
fn confirmed_url_final_save_survives_failure_but_not_a_failed_reopen() {
    let root = tempfile::tempdir().expect("temporary history directory");
    let url = "https://example.com/watch?v=same";
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(root.path().join("history.json")),
        ..PlayerState::default()
    }));
    remember_loaded_url(&state, url.to_owned());
    assert!(!state.borrow().url_history_load_confirmed);
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    assert!(!may_capture_url_poster(&state.borrow()));
    record_ready_url_poster(&state, Some(url));
    assert!(may_capture_url_poster(&state.borrow()));
    set_load_failure(&state, url.to_owned(), "late network error".to_owned());
    let eligible = || {
        let state = state.borrow();
        network_media::history_progress_is_eligible(true, state.url_history_load_confirmed)
    };
    assert!(
        eligible(),
        "confirmed URL must retain final-save eligibility after failure"
    );
    assert_eq!(state.borrow().history.search("").len(), 1);
    remember_loaded_url(&state, url.to_owned());
    set_load_failure(&state, url.to_owned(), "reopen failed".to_owned());
    assert!(
        !eligible(),
        "an old history row cannot authorize a failed new load"
    );
    assert_eq!(state.borrow().history.search("").len(), 1);
    assert!(
        !may_capture_url_poster(&state.borrow()),
        "a failed reopen must not schedule another poster capture"
    );
    clear_loaded_media_state(&state);
    assert!(!state.borrow().url_history_load_confirmed);
}

#[test]
fn only_a_confirmed_non_private_url_open_creates_the_initial_row() {
    let root = tempfile::tempdir().expect("temporary history directory");
    let history_path = root.path().join("history.json");
    let url = "https://example.com/live/channel";
    let state = Rc::new(RefCell::new(PlayerState {
        history: history::HistoryStore::open_test(history_path),
        ..PlayerState::default()
    }));

    // The load fails before `FileLoaded`.
    remember_loaded_url(&state, url.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Failed;
    history_media_loaded(&state);
    assert!(state.borrow().history.search("").is_empty());
    assert!(!may_capture_url_poster(&state.borrow()));

    // It loads in a private session.
    set_private_session(&mut state.borrow_mut(), true);
    remember_loaded_url(&state, url.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    assert!(state.borrow().history.search("").is_empty());
    assert!(
        !may_capture_url_poster(&state.borrow()),
        "private playback must not schedule a poster capture"
    );

    // It loads with the private session off.
    set_private_session(&mut state.borrow_mut(), false);
    remember_loaded_url(&state, url.to_owned());
    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    history_media_loaded(&state);
    let rows = state.borrow().history.search("");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source(), PlaylistItem::Url(url.to_owned()));
    assert_eq!(rows[0].duration, 0.0);
    assert_eq!(rows[0].state_label, "Duration unknown");
    assert!(!may_capture_url_poster(&state.borrow()));
    record_ready_url_poster(&state, Some(url));
    assert!(may_capture_url_poster(&state.borrow()));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_long_title_or_path_cannot_widen_a_recents_card() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let toast = Rc::new(StatusToast::new());
        let modest = recent_card(
            &recents_fixture_item("Short", "Videos"),
            Rc::clone(&state),
            Rc::clone(&toast),
        );
        let long_title = format!(
            "\u{1f3ac} {}#restored #4k #fanedit",
            "an-absurdly-long-title-segment ".repeat(24)
        );
        let long_location = "Season 04 - Remastered Edition \u{203a} ".repeat(12);
        let hostile = recent_card(
            &recents_fixture_item(&long_title, &long_location),
            Rc::clone(&state),
            toast,
        );

        let (modest_min, modest_natural, _, _) = modest.measure(gtk::Orientation::Horizontal, -1);
        let (hostile_min, hostile_natural, _, _) =
            hostile.measure(gtk::Orientation::Horizontal, -1);

        // The card is a fixed tile: its natural width is its floor, and the text it holds
        // makes no difference to either. A shelf of these lays out on a grid; a shelf of
        // text-shaped cards is the uneven row of #702.
        assert_eq!(
            modest_natural, hostile_natural,
            "a long title and path must not widen the card: modest {modest_natural}px, \
             hostile {hostile_natural}px"
        );
        assert_eq!(modest_min, hostile_min);
        assert_eq!(
            modest_min, modest_natural,
            "the card must ask for exactly its own width, not more"
        );
        assert!(modest_min >= RECENT_CARD_WIDTH);

        // The mechanism the card is bounded against, shown to be real: an ellipsized label
        // still reports its whole text as its natural width, so an unbounded one inside a
        // card would hand that width straight to the flow box.
        let unbounded = gtk::Label::new(Some(&long_title));
        unbounded.set_ellipsize(pango::EllipsizeMode::End);
        let (_, unbounded_natural, _, _) = unbounded.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            unbounded_natural > hostile_natural * 4,
            "an unbounded ellipsized label should still measure its whole text: \
             {unbounded_natural}px against a {hostile_natural}px card"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn clear_history_from_settings_keeps_the_playing_file_out_until_reopened() {
    // #1042: the Clear History confirmation runs `clear_history`; the progress save that
    // follows 10 s later used to put the playing file straight back into History.
    on_gtk_thread(|| {
        let root = tempfile::tempdir().expect("temporary history directory");
        let history_path = root.path().join("history.json");
        let path = root.path().join("movie.mkv");
        fs::write(&path, []).expect("test media should be written");
        let source = PlaylistItem::Local(path.clone());
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history_path.clone()),
            ..PlayerState::default()
        }));
        let toast = StatusToast::new();
        let save_progress = |at: f64| {
            record_progress_sample(
                &mut state.borrow_mut(),
                &source,
                &PlaybackState {
                    time_pos: Some(at),
                    duration: Some(600.0),
                    ..PlaybackState::default()
                },
                history::PlaybackPreferences::default(),
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
        };
        load_media_path(&state, path.clone());
        save_progress(120.0);
        assert_eq!(state.borrow().history.entry_count(), 1);

        clear_history(&state, &toast);
        assert_eq!(toast.label.text().as_str(), "Watch history cleared");
        save_progress(130.0);
        state.borrow_mut().history.written();
        assert_eq!(
            history::HistoryStore::open_test(history_path.clone()).entry_count(),
            0,
            "the playing file must stay out of the cleared History"
        );

        load_media_path(&state, path.clone());
        save_progress(140.0);
        state.borrow_mut().history.written();
        assert_eq!(
            history::HistoryStore::open_test(history_path).resume_position_for_source(&source),
            Some(140.0),
            "opening the file again records it as before"
        );
    });
}

/// A reveal launcher that succeeds only once the test releases it, so a toast change can be
/// ordered between the start of a reveal and its completion.
struct GatedRevealLauncher {
    gate: Mutex<mpsc::Receiver<()>>,
}

impl FileRevealLauncher for GatedRevealLauncher {
    fn reveal_exact(&self, _path: &Path) -> Result<(), String> {
        let _ = self.gate.lock().expect("reveal gate").recv();
        Ok(())
    }

    fn reveal_via_portal(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }

    fn open_folder(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_notice_shown_while_a_reveal_is_pending_keeps_its_text() {
    on_gtk_thread(|| {
        let toast = StatusToast::new();
        let root = unique_temp_dir("okp-toast-notice");
        let path = root.path().join("frame.png");
        fs::write(&path, b"frame").expect("test screenshot");

        // The user asks for a reveal; the launcher has not returned yet.
        let (release, gate) = mpsc::channel();
        let pending = toast
            .reveal_jobs
            .request_with(
                path,
                FileRevealPurpose::Screenshot,
                GatedRevealLauncher {
                    gate: Mutex::new(gate),
                },
            )
            .expect("reveal started");

        // A diagnostic the user has to read takes over the toast.
        toast.show_notice("Hardware decoding is unavailable");

        // The reveal finishes only now; its feedback belongs to a toast that is gone.
        release.send(()).expect("release the pending reveal");
        pending.join().expect("pending reveal worker");
        toast.drain_file_reveal_jobs();

        assert_eq!(
            toast.label.text(),
            "Hardware decoding is unavailable",
            "a reveal completion must not replace a notice the user is reading"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_saved_screenshot_toast_stays_up_while_its_reveal_is_in_flight() {
    on_gtk_thread(|| {
        let toast = StatusToast::new();
        let root = unique_temp_dir("okp-toast-reveal-hold");
        let path = root.path().join("frame.png");
        fs::write(&path, b"frame").expect("test screenshot");
        toast.show_saved_screenshot(&path);

        // The user clicks the saved path; the desktop takes longer than the toast's dwell.
        let (release, gate) = mpsc::channel();
        let pending = toast
            .reveal_jobs
            .request_with(
                path,
                FileRevealPurpose::Screenshot,
                GatedRevealLauncher {
                    gate: Mutex::new(gate),
                },
            )
            .expect("reveal started");

        let context = glib::MainContext::default();
        let past_dwell = Instant::now() + INTERACTIVE_TOAST_DWELL + Duration::from_millis(700);
        while Instant::now() < past_dwell {
            while context.iteration(false) {}
            toast.drain_file_reveal_jobs();
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            toast.revealer.reveals_child(),
            "the toast the user clicked must stay up while the reveal it offered is in flight"
        );
        assert_eq!(toast.label.text(), "Saved to");

        release.send(()).expect("release the pending reveal");
        pending.join().expect("pending reveal worker");
        assert_eq!(pump_reveal_feedback(&toast), "Opened file location");
        assert!(toast.revealer.reveals_child());
    });
}

/// Runs the GTK main context and collects reveal results until the toast settles on a reveal
/// outcome, so a test observes what the user would see after the launcher returns.
fn pump_reveal_feedback(toast: &StatusToast) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let context = glib::MainContext::default();
    loop {
        while context.iteration(false) {}
        toast.drain_file_reveal_jobs();
        let text = toast.label.text().to_string();
        if text != "Saved to" || Instant::now() >= deadline {
            return text;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A saved-screenshot toast whose reveal launcher talks to a private bus instead of the desktop.
fn saved_screenshot_toast_on(bus: &file_reveal::test_bus::PrivateBus, path: &Path) -> StatusToast {
    let toast = StatusToast::with_reveal_jobs(FileRevealJobs::with_launcher(
        DesktopFileRevealLauncher::on_bus(bus.address.as_str()),
    ));
    toast.show_saved_screenshot(path);
    assert!(
        toast.path_button.is_visible(),
        "the saved path must be shown"
    );
    assert!(
        toast.revealer.can_target(),
        "the saved-screenshot toast must accept pointer input"
    );
    toast
}

fn assert_showed_exactly(calls: &file_reveal::test_bus::ShowItemsLog, path: &Path) {
    let calls = calls.lock().expect("mock file manager call log");
    assert_eq!(
        calls.len(),
        1,
        "one activation must ask the file manager once: {calls:?}"
    );
    assert_eq!(calls[0].0.len(), 1, "unexpected ShowItems list: {calls:?}");
    assert_eq!(
        gtk::gio::File::for_uri(&calls[0].0[0]).path().as_deref(),
        Some(path),
        "ShowItems must select the saved file itself: {}",
        calls[0].0[0]
    );
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn clicking_the_saved_path_selects_the_screenshot_in_the_file_manager() {
    on_gtk_thread(|| {
        let bus = file_reveal::test_bus::PrivateBus::start();
        let (_file_manager, calls) = file_reveal::test_bus::serve_mock_file_manager(&bus);
        let root = unique_temp_dir("okp-toast-reveal-click");
        let path = root.path().join("OK Player кадр 01.png");
        fs::write(&path, b"frame").expect("test screenshot");
        let toast = saved_screenshot_toast_on(&bus, &path);

        toast.path_button.emit_clicked();

        assert_eq!(pump_reveal_feedback(&toast), "Opened file location");
        assert_showed_exactly(&calls, &path);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn keyboard_activation_of_the_saved_path_selects_the_screenshot() {
    on_gtk_thread(|| {
        let bus = file_reveal::test_bus::PrivateBus::start();
        let (_file_manager, calls) = file_reveal::test_bus::serve_mock_file_manager(&bus);
        let root = unique_temp_dir("okp-toast-reveal-keyboard");
        let path = root.path().join("frame.png");
        fs::write(&path, b"frame").expect("test screenshot");
        let toast = saved_screenshot_toast_on(&bus, &path);

        // Enter and Space on a focused GtkButton emit its `activate` keybinding signal, which
        // only clicks a realized button: put the toast in a window the way the player does.
        let window = gtk::Window::new();
        window.set_default_size(640, 360);
        window.set_child(Some(toast.widget()));
        window.present();
        let context = glib::MainContext::default();
        let realized_by = Instant::now() + Duration::from_secs(5);
        while !toast.path_button.is_realized() && Instant::now() < realized_by {
            while context.iteration(false) {}
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            toast.path_button.is_realized(),
            "the toast must be on screen"
        );
        assert!(
            toast.path_button.is_focusable() && toast.path_button.grab_focus(),
            "the saved path must take keyboard focus"
        );
        assert!(
            toast.path_button.activate(),
            "the path button must activate"
        );

        assert_eq!(pump_reveal_feedback(&toast), "Opened file location");
        assert_showed_exactly(&calls, &path);
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_copied_frame_toast_reveals_nothing() {
    on_gtk_thread(|| {
        let bus = file_reveal::test_bus::PrivateBus::start();
        let (_file_manager, calls) = file_reveal::test_bus::serve_mock_file_manager(&bus);
        let root = unique_temp_dir("okp-toast-reveal-clipboard");
        let path = root.path().join("frame.png");
        fs::write(&path, b"frame").expect("test screenshot");
        let toast = StatusToast::with_reveal_jobs(FileRevealJobs::with_launcher(
            DesktopFileRevealLauncher::on_bus(bus.address.as_str()),
        ));

        // The clipboard capture is a temporary file: the toast must not link to it.
        toast.show_screenshot("Frame copied", &path);
        assert!(!toast.path_button.is_visible());
        assert!(!toast.revealer.can_target());
        toast.path_button.emit_clicked();

        // Give a wrongly started reveal the time it would need to reach the bus.
        let context = glib::MainContext::default();
        let settle_until = Instant::now() + Duration::from_millis(750);
        while Instant::now() < settle_until {
            while context.iteration(false) {}
            toast.drain_file_reveal_jobs();
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(toast.label.text(), "Frame copied");
        assert!(
            calls.lock().expect("mock file manager call log").is_empty(),
            "a clipboard-only toast must never reach the file manager"
        );
    });
}

// The idle canvas' own width floor, measured through GTK rather than asserted about the
// source. A run of prose that neither wraps nor ellipsizes reports its whole sentence as its
// *minimum* width, and a minimum propagates up: the canvas ends up unable to be narrower
// than its longest line, gets that minimum allocated inside a narrower window, and is
// cropped instead of compressed. That is how a portrait fit left the Continue-watching
// surface with its subtitle off the right edge and the settings button cut in half (#716).

const IDLE_SUBTITLE_COPY: &str = "Pick up where you left off — or open something new.";

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn idle_canvas_copy_stops_setting_a_floor_under_the_window() {
    on_gtk_thread(|| {
        let unbounded = gtk::Label::new(Some(IDLE_SUBTITLE_COPY));
        let (unbounded_min, unbounded_natural, _, _) =
            unbounded.measure(gtk::Orientation::Horizontal, -1);
        assert_eq!(
            unbounded_min, unbounded_natural,
            "the defect this guards is a label whose minimum is its whole sentence; \
             if GTK stops reporting that, this test is measuring the wrong thing"
        );

        let reflowing = gtk::Label::new(Some(IDLE_SUBTITLE_COPY));
        reflowing_copy(&reflowing);
        let (min, natural, _, _) = reflowing.measure(gtk::Orientation::Horizontal, -1);

        assert_eq!(
            natural, unbounded_natural,
            "the canonical desktop layout renders from the natural width, which must not move"
        );
        assert!(
            min * 2 < natural,
            "reflowing copy must be able to give up most of its width: minimum {min}px \
             against a natural {natural}px"
        );
        // One Continue-watching card is the widest thing on that surface that cannot be
        // reflowed, so no run of prose beside it may ask for more.
        assert!(
            min < RECENT_CARD_WIDTH,
            "idle copy asks for {min}px, more than the {RECENT_CARD_WIDTH}px card it sits above"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_browse_top_bar_fits_narrow_windows_without_overflow() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let window = gtk::ApplicationWindow::builder().build();
        let top_bar = crate::top_bar::TopBar::new(&window);
        assert_eq!(top_bar.fold_items.len(), 5);
        assert_eq!(top_bar.fold_items[1].0, IdlePage::Youtube);
        for width in [381, 440, 639, 640, 960] {
            top_bar.sync(IdlePage::Youtube, width, false);
            assert_eq!(
                top_bar.tab_buttons[1].1.parent().unwrap().is_visible(),
                width >= 640
            );
            assert!(top_bar.tab_buttons[1].1.has_css_class("is-selected"));
            let controls = descendants_with_class(top_bar.bar.upcast_ref(), "okp-topbar-control");
            assert_eq!(
                controls.len(),
                2,
                "one search control and one overflow menu"
            );
            assert!(controls.iter().all(|w| w.is_visible()));
            assert!(controls[0].measure(gtk::Orientation::Horizontal, -1).0 > 0);
        }
        top_bar.sync(IdlePage::Youtube, 440, false);
        let (min, _, _, _) = top_bar.bar.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            min <= 440,
            "narrow top bar asks for {min}px, exceeding 440px"
        );
        top_bar.chip.update(Some(crate::top_bar::ChipModel {
            title: "A long title for a parked video",
            position: 30.,
            duration: 7200.,
            paused: false,
            audio: false,
            poster: None,
            poster_modified: None,
            texture: None,
            sleeve: None,
            tooltip: "Playing",
        }));
        window.add_css_class("okp-root");
        window.set_child(Some(&top_bar.bar));
        window.present();
        for width in [381, 400, 440, 640, 900] {
            for private in [false, true] {
                top_bar.sync(IdlePage::Youtube, width, private);
                settle_main_loop(4);
                let (min, _, _, _) = top_bar.bar.measure(gtk::Orientation::Horizontal, -1);
                assert!(
                    min <= width,
                    "{min}px exceeds {width}px with private={private}"
                );
            }
        }
        window.close();
    });
}

// --- Up Next as a virtualized list (#1035) ----------------------------------------------------

fn folder_queue_snapshot(count: usize, current: usize) -> SidePanelSnapshot {
    let playlist = (0..count)
        .map(|index| local_item(&format!("/media/folder/Clip {index:04}.mkv")))
        .collect::<Vec<_>>();
    SidePanelSnapshot {
        has_media: true,
        current_file: Some(PathBuf::from(format!(
            "/media/folder/Clip {current:04}.mkv"
        ))),
        playlist,
        queue_current: Some(current),
        queue_next: (current + 1 < count).then_some(current + 1),
        ..SidePanelSnapshot::default()
    }
}

fn queue_row_state(entry: &UpNextEntry) -> Option<okp_session::queue::QueueRowState> {
    match entry {
        UpNextEntry::Item { row, .. } => Some(row.state),
        _ => None,
    }
}

#[test]
fn up_next_projects_a_folder_queue_into_heading_and_one_entry_per_item() {
    use okp_session::queue::QueueRowState;

    let entries = up_next_entries(&folder_queue_snapshot(5000, 0));

    assert_eq!(entries.len(), 5001, "heading + 5,000 items, no card");
    assert_eq!(
        entries[0],
        UpNextEntry::Heading("FROM THIS FOLDER · 5000".to_owned())
    );
    assert_eq!(queue_row_state(&entries[1]), Some(QueueRowState::Current));
    assert_eq!(queue_row_state(&entries[2]), Some(QueueRowState::Next));
    assert_eq!(queue_row_state(&entries[3]), Some(QueueRowState::Upcoming));
    assert_eq!(current_entry_position(&entries), Some(1));

    // Activation: the playing row and the heading do nothing, other rows jump.
    assert!(!entries[0].is_activatable());
    assert!(!entries[1].is_activatable());
    assert!(matches!(entries[2].action(), SidePanelAction::Playlist(1)));
    assert!(matches!(
        entries[5000].action(),
        SidePanelAction::Playlist(4999)
    ));

    // The menu's sensitivity inputs: only the last item cannot move down.
    let UpNextEntry::Item {
        can_move_down: first_moves_down,
        has_peers,
        ..
    } = &entries[1]
    else {
        unreachable!();
    };
    assert!(*first_moves_down && *has_peers);
    let UpNextEntry::Item {
        can_move_down: last_moves_down,
        ..
    } = &entries[5000]
    else {
        unreachable!();
    };
    assert!(!last_moves_down);

    assert_eq!(entries[2].accessible_label(), "Clip 0001.mkv, next");
    assert_eq!(entries[3].accessible_label(), "Clip 0002.mkv");
}

#[test]
fn up_next_marks_played_items_behind_the_current_one() {
    use okp_session::queue::QueueRowState;

    let entries = up_next_entries(&folder_queue_snapshot(10, 4));
    let states = entries
        .iter()
        .filter_map(queue_row_state)
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [
            vec![QueueRowState::Behind; 4],
            vec![QueueRowState::Current, QueueRowState::Next],
            vec![QueueRowState::Upcoming; 4],
        ]
        .concat()
    );
    assert_eq!(current_entry_position(&entries), Some(5));
    assert_eq!(entries[1].accessible_label(), "Clip 0000.mkv, played");
}

#[test]
fn up_next_lists_the_playing_item_once_while_the_whole_queue_is_on_screen() {
    use okp_session::queue::QueueRowState;

    // Three films opened together: heading and three rows, the playing one by its badge.
    let short = up_next_entries(&folder_queue_snapshot(3, 0));
    assert_eq!(short.len(), 4, "heading + 3 items, no card: {short:?}");
    assert!(matches!(short[0], UpNextEntry::Heading(_)));
    assert_eq!(queue_row_state(&short[1]), Some(QueueRowState::Current));
    assert_eq!(current_entry_position(&short), Some(1));
    let cards = |entries: &[UpNextEntry]| {
        entries
            .iter()
            .filter(|entry| matches!(entry, UpNextEntry::Pinned { .. }))
            .count()
    };
    assert_eq!(cards(&short), 0);
    // Twelve items, the ninth playing: still one row for it and no card repeating it above
    // the list. The drawer scrolls to that row instead.
    let long = up_next_entries(&folder_queue_snapshot(12, 8));
    assert_eq!(cards(&long), 0, "{long:?}");
    assert!(matches!(long[0], UpNextEntry::Heading(_)));
    assert_eq!(long.len(), 13);
    assert_eq!(current_entry_position(&long), Some(9));
    let playing = long
        .iter()
        .filter(|entry| queue_row_state(entry) == Some(QueueRowState::Current))
        .count();
    assert_eq!(playing, 1);
}

#[test]
fn up_next_short_queue_pins_the_item_and_offers_add_files() {
    let url = "https://stream.example.com/live/channel-one.m3u8".to_owned();
    let snapshot = SidePanelSnapshot {
        has_media: true,
        current_url: Some(url.clone()),
        playlist: vec![url_item(&url)],
        queue_current: Some(0),
        ..SidePanelSnapshot::default()
    };

    let entries = up_next_entries(&snapshot);

    assert_eq!(entries.len(), 2);
    assert!(matches!(entries[0], UpNextEntry::Pinned { .. }));
    assert!(!entries[0].is_activatable());
    assert_eq!(entries[1], UpNextEntry::AddFiles);
    assert!(matches!(entries[1].action(), SidePanelAction::AddFiles));
    assert_eq!(current_entry_position(&entries), None);
}

#[test]
fn up_next_splices_only_the_rows_a_playlist_change_touches() {
    let before = up_next_entries(&folder_queue_snapshot(5000, 0));

    assert!(
        entry_splices(&before, &before).is_empty(),
        "no change, no edit"
    );

    // Moving on to the next item changes only the old/new NOW and NEXT rows.
    let advanced = up_next_entries(&folder_queue_snapshot(5000, 1));
    assert_eq!(
        entry_splices(&before, &advanced),
        vec![EntrySplice {
            position: 1,
            removed: 3,
            added: 1..4,
        }]
    );

    // A grown queue updates the heading and the former last row, then appends.
    let grown = up_next_entries(&folder_queue_snapshot(5001, 0));
    assert_eq!(
        entry_splices(&before, &grown),
        vec![
            EntrySplice {
                position: 0,
                removed: 1,
                added: 0..1,
            },
            EntrySplice {
                position: 5000,
                removed: 1,
                added: 5000..5002,
            },
        ]
    );

    // A shrunk queue removes only its tail.
    let shrunk = up_next_entries(&folder_queue_snapshot(4000, 0));
    let splices = entry_splices(&before, &shrunk);
    let touched = splices
        .iter()
        .map(|splice| splice.removed + splice.added.len())
        .sum::<usize>();
    assert!(
        touched < 1010,
        "shrinking touched {touched} rows: {splices:?}"
    );
}

#[test]
fn up_next_splices_reproduce_the_new_rows_in_order() {
    let cases = [
        (folder_queue_snapshot(50, 0), folder_queue_snapshot(50, 7)),
        (folder_queue_snapshot(50, 7), folder_queue_snapshot(10, 2)),
        (folder_queue_snapshot(10, 2), folder_queue_snapshot(60, 59)),
        (folder_queue_snapshot(1, 0), folder_queue_snapshot(80, 40)),
        (folder_queue_snapshot(80, 40), SidePanelSnapshot::default()),
    ];
    for (from, to) in cases {
        let old = up_next_entries(&from);
        let new = up_next_entries(&to);
        let mut applied = old.clone();
        for splice in entry_splices(&old, &new) {
            applied.splice(
                splice.position..splice.position + splice.removed,
                new[splice.added.clone()].iter().cloned(),
            );
        }
        assert_eq!(applied, new);
    }
}

#[test]
fn up_next_falls_back_to_one_splice_when_changes_are_scattered() {
    let old = up_next_entries(&folder_queue_snapshot(200, 0));
    let mut new = old.clone();
    // Every other row renamed: more runs than are worth separate edits.
    for entry in new.iter_mut().skip(2).step_by(2) {
        if let UpNextEntry::Item { row, .. } = entry {
            row.title.push_str(" (renamed)");
        }
    }
    let splices = entry_splices(&old, &new);
    assert_eq!(splices.len(), 1, "{splices:?}");
    assert_eq!(splices[0].position, 2);
}

pub(crate) fn settle_main_loop(rounds: usize) {
    let context = glib::MainContext::default();
    for _ in 0..rounds {
        while context.pending() {
            context.iteration(false);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Every realized `row` node in the Up Next scroller: one per bound list view item, or one
/// per item of a list box. Counted from the scroller so a regression to any other
/// container is still caught.
fn up_next_rows(list: &UpNextList) -> Vec<gtk::Widget> {
    fn collect(widget: &gtk::Widget, rows: &mut Vec<gtk::Widget>) {
        if widget.css_name() == "row" {
            rows.push(widget.clone());
            return;
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            collect(&next, rows);
            child = next.next_sibling();
        }
    }
    let mut rows = Vec::new();
    collect(list.scroller.upcast_ref(), &mut rows);
    rows
}

fn widget_count(widget: &gtk::Widget) -> usize {
    let mut count = 1;
    let mut child = widget.first_child();
    while let Some(widget) = child {
        count += widget_count(&widget);
        child = widget.next_sibling();
    }
    count
}

fn row_labels(row: &gtk::Widget) -> Vec<String> {
    let mut labels = Vec::new();
    if let Some(label) = row.downcast_ref::<gtk::Label>() {
        labels.push(label.text().to_string());
    }
    let mut child = row.first_child();
    while let Some(widget) = child {
        labels.extend(row_labels(&widget));
        child = widget.next_sibling();
    }
    labels
}

pub(crate) fn find_descendant<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<T> {
    if let Some(found) = widget.downcast_ref::<T>() {
        return Some(found.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_descendant::<T>(&widget) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// A side-panel-sized window holding the Up Next list, as the player lays it out.
fn up_next_window(state: &Rc<RefCell<PlayerState>>) -> (gtk::Window, UpNextList) {
    let list = UpNextList::new(state);
    let window = gtk::Window::new();
    window.set_default_size(SIDE_PANEL_WIDTH, 600);
    window.set_child(Some(&list.scroller));
    window.present();
    settle_main_loop(20);
    (window, list)
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_of_five_thousand_items_realizes_rows_only_for_the_visible_part() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let (window, list) = up_next_window(&state);

        let started = Instant::now();
        let touched = list.set_entries(up_next_entries(&folder_queue_snapshot(5000, 0)));
        let spliced = started.elapsed();
        settle_main_loop(20);

        let model_len = list.view.model().map_or(0, |model| model.n_items());
        let rows = up_next_rows(&list);
        let widgets = widget_count(list.scroller.upcast_ref());
        println!(
            "UPNEXT 5000 items: model={model_len} rows={} widgets={widgets} splice={spliced:?}",
            rows.len()
        );
        assert_eq!(model_len, 5001);
        assert_eq!(list.len(), 5001);
        assert_eq!(touched, 5001);
        // A one-row-per-item list realizes 5,001 rows and ~60,000 widgets here.
        assert!(
            !rows.is_empty() && rows.len() <= 250,
            "the list realized {} rows for 5,001 entries",
            rows.len()
        );
        assert!(widgets <= 4000, "the list holds {widgets} widgets");

        // Scrolling to the far end binds the rows there instead of growing the list.
        list.scroll_to(5000);
        settle_main_loop(20);
        let rows = up_next_rows(&list);
        assert!(rows.len() <= 250, "{} rows after scrolling", rows.len());
        assert!(
            rows.iter()
                .any(|row| row_labels(row).contains(&"Clip 4999".to_owned())),
            "the last item is on screen after scrolling to it"
        );
        // GTK recycles the row nodes it scrolled away from (the card, the heading, the
        // playing row): every row must carry the classes of what it shows now.
        let mut queue_rows = 0;
        for row in &rows {
            let labels = row_labels(row);
            let shows = |text: &str| labels.iter().any(|label| label == text);
            let expected: &[&str] = if shows("NOW PLAYING") {
                &["okp-now-playing-pinned-row", "is-current"]
            } else if labels
                .iter()
                .any(|label| label.starts_with("From this folder"))
            {
                &["okp-panel-heading-row"]
            } else if shows("Now") {
                &["okp-up-next-row", "is-current"]
            } else {
                queue_rows += 1;
                &["okp-up-next-row"]
            };
            // GTK lists a node's classes in interned-name order, which depends on which
            // names the process met first (a loaded stylesheet, an earlier test): compare
            // them as a set.
            let mut ours = row
                .css_classes()
                .iter()
                .map(|class| class.to_string())
                .filter(|class| class.starts_with("okp-") || class.starts_with("is-"))
                .collect::<Vec<_>>();
            ours.sort();
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            assert_eq!(ours, expected, "row showing {labels:?}");
        }
        assert!(queue_rows > 10, "the rows around the end are queue rows");
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_rows_carry_the_list_box_classes_badges_and_tooltips() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let (window, list) = up_next_window(&state);
        list.set_entries(up_next_entries(&folder_queue_snapshot(20, 3)));
        settle_main_loop(20);

        let rows = up_next_rows(&list);
        let row_with = |text: &str| {
            rows.iter()
                .find(|row| row_labels(row).iter().any(|label| label == text))
                .cloned()
                .unwrap_or_else(|| panic!("no row shows {text:?}"))
        };

        let heading = row_with("From this folder · 20");
        assert!(heading.has_css_class("okp-panel-heading-row"));
        assert!(!heading.has_css_class("okp-up-next-row"));
        assert!(
            !rows
                .iter()
                .any(|row| row.has_css_class("okp-now-playing-pinned-row")),
            "multi-item queues list the playing item once in the queue instead of duplicating it in a pinned card"
        );

        let behind = row_with("Clip 0000");
        assert!(behind.has_css_class("okp-up-next-row"));
        assert!(behind.has_css_class("is-behind"));
        assert_eq!(
            behind.tooltip_text().as_deref(),
            Some("/media/folder/Clip 0000.mkv")
        );

        let now = rows
            .iter()
            .find(|row| {
                row.has_css_class("okp-up-next-row") && row_labels(row).contains(&"Now".to_owned())
            })
            .expect("the playing item's row");
        assert!(now.has_css_class("is-current"));
        assert!(row_labels(now).contains(&"Clip 0003".to_owned()));

        let next = row_with("Next");
        assert!(row_labels(&next).contains(&"Clip 0004".to_owned()));
        assert!(!next.has_css_class("is-current") && !next.has_css_class("is-behind"));
        let upcoming = row_with("Clip 0005");
        assert!(
            row_labels(&upcoming).contains(&"6".to_owned()),
            "queue number"
        );

        // Rows are reorderable: a drag source on the handle, a drop target on the row.
        let has_controller = |widget: &gtk::Widget, kind: glib::Type| {
            let controllers = widget.observe_controllers();
            (0..controllers.n_items()).any(|index| {
                controllers
                    .item(index)
                    .is_some_and(|controller| controller.type_().is_a(kind))
            })
        };
        assert!(has_controller(&upcoming, gtk::DropTarget::static_type()));
        let handle = {
            let mut found = None;
            let mut stack = vec![upcoming.clone()];
            while let Some(widget) = stack.pop() {
                if widget.has_css_class("okp-up-next-drag-handle") {
                    found = Some(widget.clone());
                    break;
                }
                let mut child = widget.first_child();
                while let Some(next) = child {
                    child = next.next_sibling();
                    stack.push(next);
                }
            }
            found.expect("a drag handle on the row")
        };
        assert!(has_controller(&handle, gtk::DragSource::static_type()));

        // A recycled row drops the classes of what it showed before.
        list.set_entries(up_next_entries(&folder_queue_snapshot(20, 0)));
        settle_main_loop(20);
        let rows = up_next_rows(&list);
        assert!(
            !rows.iter().any(|row| row.has_css_class("is-behind")),
            "no item is behind the first one"
        );
        assert_eq!(
            rows.iter()
                .filter(
                    |row| row.has_css_class("okp-up-next-row") && row.has_css_class("is-current")
                )
                .count(),
            1
        );
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_keeps_its_rows_and_scroll_position_when_now_playing_moves() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let (window, list) = up_next_window(&state);
        list.set_entries(up_next_entries(&folder_queue_snapshot(5000, 2500)));
        let current = list.current_position().expect("a playing row");
        assert_eq!(current, 2501);
        list.scroll_to(current);
        settle_main_loop(30);

        let adjustment = list.scroller.vadjustment();
        let offset = adjustment.value();
        assert!(offset > 0.0, "scrolled to the playing row");
        let rows = up_next_rows(&list);
        assert!(
            rows.iter()
                .any(|row| row.has_css_class("okp-up-next-row") && row.has_css_class("is-current")),
            "the playing row is on screen"
        );

        let touched = list.set_entries(up_next_entries(&folder_queue_snapshot(5000, 2499)));
        settle_main_loop(20);
        assert!(
            touched <= 8,
            "moving NOW back one row touched {touched} rows"
        );
        assert!(
            (adjustment.value() - offset).abs() < 1.0,
            "scroll moved from {offset} to {}",
            adjustment.value()
        );
        assert_eq!(list.current_position(), Some(2500));
        assert_eq!(
            list.entry(2500).map(|entry| entry.accessible_label()),
            Some("Clip 2499.mkv, now playing".to_owned())
        );
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_row_menu_builds_on_open_and_runs_queue_actions() {
    on_gtk_thread(|| {
        let items = (0..4)
            .map(|index| local_item(&format!("/media/folder/Clip {index:04}.mkv")))
            .collect::<Vec<_>>();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        state.borrow_mut().playlist = test_playlist(items.clone(), Some(&items[0]), false);
        let snapshot = SidePanelSnapshot {
            queue_current: Some(0),
            queue_next: Some(1),
            current_file: Some(PathBuf::from("/media/folder/Clip 0000.mkv")),
            playlist: items.clone(),
            has_media: true,
            ..SidePanelSnapshot::default()
        };
        let (window, list) = up_next_window(&state);
        list.set_entries(up_next_entries(&snapshot));
        settle_main_loop(20);

        let rows = up_next_rows(&list);
        let row_menu = |title: &str| {
            let row = rows
                .iter()
                .find(|row| {
                    row.has_css_class("okp-up-next-row")
                        && row_labels(row).contains(&title.to_owned())
                })
                .unwrap_or_else(|| panic!("no queue row for {title}"));
            find_descendant::<gtk::MenuButton>(row).expect("a row menu")
        };
        let menu_actions = |menu: &gtk::MenuButton| {
            assert!(menu.popover().is_none(), "the menu is built when it opens");
            menu.popup();
            settle_main_loop(5);
            let popover = menu.popover().expect("opening builds the menu");
            let mut buttons = Vec::new();
            let mut child = popover.child().expect("menu content").first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    buttons.push(button.clone());
                }
                child = widget.next_sibling();
            }
            menu.popdown();
            buttons
        };
        let sensitivity = |buttons: &[gtk::Button]| {
            buttons
                .iter()
                .map(|button| {
                    (
                        menu_action_parts(button).1.unwrap_or_default(),
                        button.is_sensitive(),
                    )
                })
                .collect::<Vec<_>>()
        };

        let playing = menu_actions(&row_menu("Clip 0000"));
        assert_eq!(
            sensitivity(&playing),
            [
                ("Move up".to_owned(), false),
                ("Play next".to_owned(), false),
                ("Move down".to_owned(), true),
                ("Remove from queue".to_owned(), false),
                ("Clear queue".to_owned(), true),
            ]
        );
        let last = menu_actions(&row_menu("Clip 0003"));
        assert_eq!(
            sensitivity(&last),
            [
                ("Move up".to_owned(), true),
                ("Play next".to_owned(), true),
                ("Move down".to_owned(), false),
                ("Remove from queue".to_owned(), true),
                ("Clear queue".to_owned(), true),
            ]
        );

        // "Play next" moves the last item behind the playing one.
        last[1].emit_clicked();
        assert_eq!(state.borrow().playlist.list().items()[1], items[3]);
        // "Clear queue" keeps only the playing item.
        playing[4].emit_clicked();
        assert_eq!(state.borrow().playlist.list().items(), &items[..1]);
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_opened_on_a_playing_row_deep_in_the_queue_shows_rows_around_it() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        // The panel page is filled and scrolled while still hidden, as when the Up Next
        // tab is picked: the view is mapped only afterwards.
        let list = UpNextList::new(&state);
        let stack = gtk::Stack::new();
        let chapters = gtk::Label::new(Some("chapters"));
        stack.add_named(&chapters, Some(SIDE_PANEL_PAGE_CHAPTERS));
        stack.add_named(&list.scroller, Some(SIDE_PANEL_PAGE_UP_NEXT));
        stack.set_visible_child_name(SIDE_PANEL_PAGE_CHAPTERS);
        let window = gtk::Window::new();
        window.set_default_size(SIDE_PANEL_WIDTH, 600);
        window.set_child(Some(&stack));
        window.present();
        settle_main_loop(20);

        list.set_entries(up_next_entries(&folder_queue_snapshot(5000, 2500)));
        stack.set_visible_child_name(SIDE_PANEL_PAGE_UP_NEXT);
        list.scroll_to(list.current_position().expect("a playing row"));
        settle_main_loop(30);

        let rows = up_next_rows(&list);
        let shown = rows
            .iter()
            .filter(|row| row.is_drawable() && row.allocated_height() > 0)
            .map(row_labels)
            .collect::<Vec<_>>();
        println!(
            "UPNEXT deep scroll: {} rows, drawable {:?}",
            rows.len(),
            shown.len()
        );
        assert!(
            shown.iter().any(|labels| labels.contains(&"Now".to_owned())
                && labels.contains(&"Clip 2500".to_owned())),
            "the playing queue row is on screen: {shown:?}"
        );
        assert!(
            shown.len() >= 8,
            "a full panel of rows around it: {shown:?}"
        );
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_enter_activates_queue_rows_but_not_the_playing_row_card_or_heading() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let (window, list) = up_next_window(&state);
        let activated = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&activated);
        list.view
            .connect_activate(move |_, position| record.borrow_mut().push(position));
        list.set_entries(up_next_entries(&folder_queue_snapshot(20, 3)));
        settle_main_loop(20);

        let rows = up_next_rows(&list);
        let press_enter = |pick: &dyn Fn(&gtk::Widget) -> bool| {
            let row = rows
                .iter()
                .find(|row| pick(row))
                .expect("a row to press Enter on");
            // The key binding GTK's list rows install for Enter / Space.
            row.emit_by_name::<()>("activate-keybinding", &[]);
            settle_main_loop(2);
        };
        let shows = |text: &'static str| {
            move |row: &gtk::Widget| row_labels(row).iter().any(|label| label == text)
        };

        press_enter(&shows("From this folder · 20"));
        press_enter(&shows("Now"));
        assert!(activated.borrow().is_empty(), "{:?}", activated.borrow());

        press_enter(&shows("Next"));
        press_enter(&shows("Clip 0000"));
        // Heading, then items: Clip 0004 (next) sits at 5, Clip 0000 (played) at 1.
        assert_eq!(*activated.borrow(), vec![5, 1]);
        let actions = activated
            .borrow()
            .iter()
            .map(|position| list.entry(*position as usize).map(|entry| entry.action()))
            .map(|action| match action {
                Some(SidePanelAction::Playlist(index)) => Some(index),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(actions, vec![Some(4), Some(0)]);
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_cleared_before_it_is_shown_drops_the_scroll_asked_for_the_old_queue() {
    on_gtk_thread(|| {
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let list = UpNextList::new(&state);
        // Asked while the panel is not on screen: the scroll waits for the first layout.
        list.set_entries(up_next_entries(&folder_queue_snapshot(200, 150)));
        list.scroll_to(list.current_position().expect("a playing row"));
        list.clear();
        list.set_entries(up_next_entries(&folder_queue_snapshot(200, 0)));

        let window = gtk::Window::new();
        window.set_default_size(SIDE_PANEL_WIDTH, 600);
        window.set_child(Some(&list.scroller));
        window.present();
        settle_main_loop(30);

        assert_eq!(
            list.scroller.vadjustment().value(),
            0.0,
            "the new queue opens at its top, where its playing row is"
        );
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_rows_keep_icon_and_title_in_one_column_whatever_the_lane_shows() {
    fn with_class(widget: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
        if widget.has_css_class(class) {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            if let Some(found) = with_class(&next, class) {
                return Some(found);
            }
            child = next.next_sibling();
        }
        None
    }

    on_gtk_thread(|| {
        // The lane's fixed width is a stylesheet rule, so lay the rows out under it.
        let css = AppStylesheet::install();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let (window, list) = up_next_window(&state);
        // Played rows (check mark), the playing row (NOW), the next row (NEXT) and
        // numbered upcoming rows, all in one visible screen.
        // Short titles leave the row free width, which is what an expanding lane took.
        list.set_entries(up_next_entries(&folder_queue_snapshot(9, 3)));
        settle_main_loop(20);

        let columns = up_next_rows(&list)
            .iter()
            .filter(|row| row.has_css_class("okp-up-next-row"))
            // Only rows fully inside the viewport: rows the list keeps just past its edge
            // can be bound but not laid out yet.
            .filter(|row| {
                row.compute_bounds(&list.scroller).is_some_and(|bounds| {
                    bounds.height() > 0.0
                        && bounds.y() >= 0.0
                        && bounds.y() + bounds.height() <= list.scroller.height() as f32
                })
            })
            .map(|row| {
                let x_in_row = |class: &str| {
                    let widget = with_class(row, class)
                        .unwrap_or_else(|| panic!("a {class} in {:?}", row_labels(row)));
                    let bounds = widget.compute_bounds(row).expect("laid out in the row");
                    (bounds.x().round() as i32, bounds.width().round() as i32)
                };
                let labels = row_labels(row);
                let lane = x_in_row("okp-up-next-lane");
                let icon = x_in_row("okp-up-next-source-icon");
                let title = x_in_row("okp-up-next-file");
                (labels, lane.1, icon.0, title.0)
            })
            .collect::<Vec<_>>();
        for (labels, lane_width, icon_x, title_x) in &columns {
            println!(
                "UPNEXT column {labels:?}: lane_w={lane_width} icon_x={icon_x} title_x={title_x}"
            );
        }

        // Captured before the assertions, so a failing layout is on record too.
        if let Some(dir) = env::var_os("OKP_UP_NEXT_SHOT_DIR").map(PathBuf::from) {
            let settings = gtk::Settings::default().expect("GTK settings");
            let prefer_dark = settings.is_gtk_application_prefer_dark_theme();
            for (theme, dark) in [("light", false), ("dark", true)] {
                settings.set_gtk_application_prefer_dark_theme(dark);
                settle_main_loop(10);
                let snapshot = gtk::Snapshot::new();
                gtk::WidgetPaintable::new(Some(&window)).snapshot(
                    &snapshot,
                    f64::from(window.width()),
                    f64::from(window.height()),
                );
                let node = snapshot.to_node().expect("a rendered list");
                let texture = window
                    .renderer()
                    .expect("a window renderer")
                    .render_texture(&node, None);
                let path = dir.join(format!("up-next-rows-{theme}.png"));
                texture.save_to_png(&path).expect("write the list shot");
                println!("UPNEXT shot {}", path.display());
            }
            settings.set_gtk_application_prefer_dark_theme(prefer_dark);
        }

        let lane_shows = |text: &str| columns.iter().any(|(labels, ..)| labels[0] == text);
        assert!(
            lane_shows("Now") && lane_shows("Next") && lane_shows("6"),
            "{columns:?}"
        );
        assert!(
            columns
                .iter()
                .filter(|(labels, ..)| labels.len() == 1)
                .count()
                == 3,
            "three played rows carry only their title: {columns:?}"
        );

        let (_, lane_width, icon_x, title_x) = &columns[0];
        for column in &columns {
            assert_eq!(
                (&column.1, &column.2, &column.3),
                (lane_width, icon_x, title_x),
                "every row keeps the lane width, icon and title column: {column:?} vs {:?}",
                columns[0]
            );
        }
        window.close();
        drop(css);
    });
}

/// A registered application for the windows of one display-backed test. Each has its own id:
/// two applications without one export the same object path, so with a session bus present
/// the second could not register.
pub(crate) fn test_application() -> gtk::Application {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let app = gtk::Application::builder()
        .application_id(format!(
            "{APP_APPLICATION_ID}.Test{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    app
}

/// The player stylesheet on the test display for as long as the guard lives, so a
/// display-backed test can lay widgets out under it without leaking it into the next test.
pub(crate) struct AppStylesheet(gtk::CssProvider);

impl AppStylesheet {
    pub(crate) fn install() -> Self {
        let provider = gtk::CssProvider::new();
        provider.load_from_data(&css::stylesheet());
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().expect("a test display"),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        Self(provider)
    }
}

impl Drop for AppStylesheet {
    fn drop(&mut self) {
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_remove_provider_for_display(&display, &self.0);
        }
    }
}

/// A mark is drawn on the rail, while the time under the pointer is counted across the seek
/// scale. When the two differ, hovering a mark names another time and a click lands beside it.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn the_pointer_is_measured_along_the_rail_as_drawn() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let app = test_application();
        let window = gtk::ApplicationWindow::builder().application(&app).build();
        let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        seek.set_draw_value(false);
        seek.set_size_request(600, TIMELINE_HEIGHT);
        seek.add_css_class("okp-seek");
        let timeline = gtk::Overlay::new();
        timeline.set_halign(gtk::Align::Center);
        timeline.set_child(Some(&seek));
        window.set_child(Some(&timeline));
        window.present();
        settle_main_loop(20);

        let rail = timeline_geometry(timeline.width(), TIMELINE_HEIGHT, 0.0, 0.0).trough;
        let start = seek
            .compute_point(&timeline, &gtk::graphene::Point::new(0.0, 0.0))
            .expect("the scale is inside the timeline");
        assert_eq!(f64::from(start.x()), rail.x);
        assert_eq!(f64::from(seek.width()), rail.width);
        window.close();
    });
}

/// GTK drops a declaration it cannot parse and only logs a warning, so a web-only property
/// name silently loses its rule.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn gtk_accepts_every_declaration_of_the_app_stylesheet() {
    on_gtk_thread(|| {
        let provider = gtk::CssProvider::new();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&errors);
        provider.connect_parsing_error(move |_, section, error| {
            seen.borrow_mut().push(format!("{section}: {error}"));
        });
        provider.load_from_data(&css::stylesheet());
        assert!(errors.borrow().is_empty(), "{:#?}", errors.borrow());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_top_bar_pills_keep_a_gap_from_each_other_and_from_the_window_buttons() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let window = gtk::ApplicationWindow::builder()
            .default_width(900)
            .default_height(200)
            .build();
        let chrome = build_player_window_chrome(&window, Rc::new(StatusToast::new()));
        chrome.xray_button.set_visible(true);
        window.set_child(Some(chrome.widget()));
        window.present();
        settle_main_loop(20);
        let edges = |widget: &gtk::Widget| {
            let bounds = widget.compute_bounds(&chrome.bar).expect("laid out");
            (bounds.x(), bounds.x() + bounds.width())
        };
        let xray = edges(chrome.xray_button.upcast_ref());
        let feedback = edges(chrome.feedback_button.upcast_ref());
        let controls = edges(chrome.controls.upcast_ref());
        assert_eq!(
            feedback.0 - xray.1,
            6.0,
            "xray {xray:?} feedback {feedback:?}"
        );
        assert_eq!(
            controls.0 - feedback.1,
            6.0,
            "feedback {feedback:?} window buttons {controls:?}"
        );
        window.close();
    });
}

/// The icon and text a flat menu action shows: (icon name, label text, icon drawn).
fn menu_action_parts(button: &gtk::Button) -> (Option<String>, Option<String>, bool) {
    let image = find_descendant::<gtk::Image>(button.upcast_ref());
    let label = find_descendant::<gtk::Label>(button.upcast_ref());
    (
        image
            .as_ref()
            .and_then(|image| image.icon_name())
            .map(|name| name.to_string()),
        label.map(|label| label.text().to_string()),
        image.is_some_and(|image| image.is_drawable() && image.allocated_width() > 0),
    )
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn history_and_queue_menu_actions_show_their_icon_beside_readable_text() {
    on_gtk_thread(|| {
        chrome_icons::register_chrome_icons();
        let css = AppStylesheet::install();
        let shot_dir = env::var_os("OKP_MENU_ACTION_SHOT_DIR").map(PathBuf::from);
        let settings = gtk::Settings::default().expect("GTK settings");
        let prefer_dark = settings.is_gtk_application_prefer_dark_theme();
        for theme in ["is-light", "is-dark"] {
            settings.set_gtk_application_prefer_dark_theme(theme == "is-dark");
            let actions = [
                ("okp-go-down-symbolic", "Save video…"),
                ("okp-list-remove-symbolic", "Remove from history"),
                ("okp-edit-clear-symbolic", "Move to Trash…"),
            ];
            let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
            list.add_css_class("okp-history-actions-popover");
            let buttons = actions
                .iter()
                .map(|(icon, label)| {
                    let button = history_view::history_action_button(icon, label);
                    list.append(&button);
                    button
                })
                .collect::<Vec<_>>();
            let queue_action = playlist_menu_action("okp-go-up-symbolic", "Move up", true);
            list.append(&queue_action);

            let window = gtk::Window::new();
            window.add_css_class(theme);
            window.set_default_size(240, 200);
            window.set_child(Some(&list));
            window.present();
            settle_main_loop(20);

            let theme_icons = gtk::IconTheme::for_display(&gdk::Display::default().unwrap());
            for (button, (icon, label)) in buttons.iter().zip(actions) {
                assert!(button.has_css_class("okp-history-menu-action"));
                let parts = menu_action_parts(button);
                println!("MENU {theme} {parts:?}");
                assert_eq!(
                    parts,
                    (Some(icon.to_owned()), Some(label.to_owned()), true),
                    "the History action shows its icon and its text"
                );
                assert!(theme_icons.has_icon(icon), "{icon} ships with the player");
            }
            let queue_parts = menu_action_parts(&queue_action);
            println!("MENU {theme} {queue_parts:?}");
            assert_eq!(
                queue_parts,
                (
                    Some("okp-go-up-symbolic".to_owned()),
                    Some("Move up".to_owned()),
                    true
                )
            );
            // The icon leads the text on one line.
            let icon = find_descendant::<gtk::Image>(buttons[1].upcast_ref()).unwrap();
            let text = find_descendant::<gtk::Label>(buttons[1].upcast_ref()).unwrap();
            let icon_bounds = icon.compute_bounds(&buttons[1]).unwrap();
            let text_bounds = text.compute_bounds(&buttons[1]).unwrap();
            assert!(icon_bounds.x() + icon_bounds.width() <= text_bounds.x());
            assert!(
                (icon_bounds.y() + icon_bounds.height() / 2.0
                    - (text_bounds.y() + text_bounds.height() / 2.0))
                    .abs()
                    <= 2.0
            );

            if let Some(dir) = &shot_dir {
                let (width, height) = (list.width(), list.height());
                let snapshot = gtk::Snapshot::new();
                gtk::WidgetPaintable::new(Some(&window)).snapshot(
                    &snapshot,
                    f64::from(window.width()),
                    f64::from(window.height()),
                );
                let node = snapshot.to_node().expect("a rendered menu");
                let texture = window
                    .renderer()
                    .expect("a window renderer")
                    .render_texture(&node, None);
                let path = dir.join(format!("history-menu-{theme}.png"));
                texture.save_to_png(&path).expect("write the menu baseline");
                println!("MENU shot {} ({width}x{height})", path.display());
            }
            window.close();
        }
        settings.set_gtk_application_prefer_dark_theme(prefer_dark);
        drop(css);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_recents_card_whose_file_is_gone_says_so_instead_of_doing_nothing() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().expect("temporary media directory");
        let path = root.path().join("Gone.mkv");
        fs::write(&path, b"not really media").expect("fixture media file");
        let mut item = recents_fixture_item("Gone", "Videos");
        item.path = path.to_string_lossy().into_owned();

        let state = Rc::new(RefCell::new(PlayerState::default()));
        let toast = Rc::new(StatusToast::new());
        let card = recent_card(&item, Rc::clone(&state), Rc::clone(&toast));
        // Listed while present, then deleted before the click (another app, a rename).
        fs::remove_file(&path).expect("remove the fixture file");

        card.emit_clicked();
        settle_main_loop(2);
        println!("RECENTS missing: toast {:?}", toast.label.text());
        assert_eq!(toast.label.text(), "History file is no longer available");
        assert!(toast.widget().reveals_child(), "the notice is shown");
        let state = state.borrow();
        assert!(state.current_file.is_none(), "nothing was loaded");
        assert!(
            state.playlist.list().items().is_empty(),
            "nothing was queued"
        );
    });
}

/// Every descendant of `widget` (itself included) that carries `class`, in tree order.
pub(crate) fn descendants_with_class(widget: &gtk::Widget, class: &str) -> Vec<gtk::Widget> {
    let mut found = Vec::new();
    if widget.has_css_class(class) {
        found.push(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        found.extend(descendants_with_class(&next, class));
        child = next.next_sibling();
    }
    found
}

fn label_text_with_class(widget: &gtk::Widget, class: &str) -> Option<String> {
    descendants_with_class(widget, class)
        .first()
        .and_then(|label| label.downcast_ref::<gtk::Label>())
        .map(|label| label.text().to_string())
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn continue_watching_rebuilds_on_the_history_changed_event_not_on_every_poll() {
    // #993: Welcome (the Recents shelf and Continue watching) and History used to re-read the
    // history on every 200 ms engine poll. Keep the other refresh inputs fixed while
    // checking that the session's `changed` event is what reveals a new row.
    on_gtk_thread(|| {
        let root = tempfile::tempdir().expect("temporary history directory");
        let media = root.path().join("Episode.mkv");
        fs::write(&media, b"media").expect("media fixture");
        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder().build();
        window.set_default_size(900, 600);
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        let mut inputs = IdleInputs::now(&state.borrow());
        let refresh =
            |inputs| surface.refresh_for_inputs(&window, &state, Rc::clone(&toast), inputs);
        refresh(inputs);
        let shelf = || surface.model.borrow().clone();
        assert_eq!(shelf(), Some(okp_core::recents_shelf::WelcomeShelf::Empty));

        let record = |position| {
            state.borrow_mut().history.record_source_with_title(
                &PlaylistItem::Local(media.clone()),
                position,
                600.0,
                false,
                false,
                okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
            );
        };
        // Recorded, not yet handed to the writer: no event, so the poll leaves Welcome alone.
        record(120.0);
        assert!(!history::report_history_events(
            state.borrow_mut().history.poll_events()
        ));
        refresh(inputs);
        assert_eq!(
            shelf(),
            Some(okp_core::recents_shelf::WelcomeShelf::Empty),
            "an engine poll without a history event does not re-read the history"
        );

        // The save announces `changed`: the next poll rebuilds Continue watching.
        state.borrow_mut().history.save();
        if history::report_history_events(state.borrow_mut().history.poll_events()) {
            surface.mark_stale();
        }
        refresh(inputs);
        let item = || match shelf() {
            Some(okp_core::recents_shelf::WelcomeShelf::Items(mut items)) => {
                assert_eq!(items.len(), 1);
                items.pop().unwrap()
            }
            other => panic!("Continue watching should list the episode: {other:?}"),
        };
        assert_eq!(item().source(), PlaylistItem::Local(media.clone()));
        assert_eq!(item().position, 120.0);

        // The independent minute refresh still rebuilds even without a history event.
        record(180.0);
        refresh(inputs);
        assert_eq!(item().position, 120.0);
        inputs.minute += 1;
        refresh(inputs);
        assert_eq!(item().position, 180.0);
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn history_page_lists_a_deleted_file_as_missing_and_keeps_it_removable() {
    on_gtk_thread(|| {
        chrome_icons::register_chrome_icons();
        let css = AppStylesheet::install();
        let root = tempfile::tempdir().expect("temporary history directory");
        let present = root.path().join("Present.mkv");
        fs::write(&present, b"media").expect("present media");
        let gone = root.path().join("Gone.mkv");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64;
        let mut document = okp_core::history::History::default();
        for (path, title, updated_at_unix) in
            [(&gone, "Gone", now - 60), (&present, "Present", now - 120)]
        {
            document.files.insert(
                path.to_string_lossy().into_owned(),
                okp_core::history::FileEntry {
                    position: 900.0,
                    duration: 3600.0,
                    updated_at_unix,
                    title: Some(title.to_owned()),
                    ..Default::default()
                },
            );
        }
        let history_path = root.path().join("history.json");
        fs::write(
            &history_path,
            serde_json::to_vec_pretty(&document).expect("serialise history"),
        )
        .expect("history file");

        let state = Rc::new(RefCell::new(PlayerState {
            history: history::HistoryStore::open_test(history_path.clone()),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder().build();
        window.set_default_size(900, 600);
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(60);

        let list = descendants_with_class(surface.history_host.upcast_ref(), "okp-view-tab")
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some("List"))
            .expect("History view selector");
        list.emit_clicked();
        settle_main_loop(40);
        assert!(list.has_css_class("is-selected"));
        let rows = descendants_with_class(surface.history_host.upcast_ref(), "okp-history-row");
        let described: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    label_text_with_class(row, "okp-history-row-title").unwrap_or_default(),
                    row.is_sensitive(),
                    label_text_with_class(row, "okp-history-missing-label"),
                )
            })
            .collect();
        println!("HISTORY rows {described:?}");
        assert_eq!(
            described,
            vec![
                ("Gone".to_owned(), false, Some("Missing".to_owned())),
                ("Present".to_owned(), true, None),
            ],
            "a deleted file stays listed, says Missing and cannot be resumed"
        );
        let gone_row = &rows[0];
        assert!(
            descendants_with_class(gone_row, "okp-media-thumb-progress").is_empty(),
            "a missing file shows no progress bar"
        );
        assert!(
            descendants_with_class(&rows[1], "okp-media-thumb-progress").len() == 1,
            "an available file keeps its progress bar"
        );

        // Its actions stay usable: removing it from History works.
        let wrap = gone_row
            .parent()
            .expect("the row sits in its overlay")
            .downcast::<gtk::Overlay>()
            .expect("row overlay");
        let actions =
            find_descendant::<gtk::MenuButton>(wrap.upcast_ref()).expect("row actions button");
        assert!(
            actions.is_sensitive(),
            "the actions of a missing row stay usable"
        );
        actions.popup();
        let popover = actions.popover().expect("actions popover");
        let remove = descendants_with_class(popover.upcast_ref(), "okp-history-menu-action")
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| {
                find_descendant::<gtk::Label>(button.upcast_ref())
                    .is_some_and(|label| label.text() == "Remove from history")
            })
            .expect("Remove from history action");
        remove.emit_clicked();
        settle_main_loop(20);
        let remaining = okp_core::history::History::load(
            &fs::read_to_string(&history_path).expect("history after removal"),
        )
        .expect("history loads");
        assert!(
            !remaining
                .files
                .contains_key(&gone.to_string_lossy().into_owned()),
            "the missing entry was removed from the file"
        );
        assert_eq!(remaining.files.len(), 1);

        window.close();
        drop(css);
    });
}

/// A store with one file per `(name, position, minute)`, the highest minute watched last. The
/// minutes count from a fixed day long past: rows differ only where a test makes them differ,
/// and all of them are in the same date group.
pub(crate) fn history_of(
    root: &Path,
    revision: &str,
    files: &[(&str, f64, i64)],
) -> history::HistoryStore {
    const DAY: i64 = 1_700_000_000;
    let mut document = okp_core::history::History::default();
    for (name, position, minute) in files {
        let path = root.join(format!("{name}.mkv"));
        fs::write(&path, b"media").expect("media");
        document.files.insert(
            path.to_string_lossy().into_owned(),
            okp_core::history::FileEntry {
                position: *position,
                duration: 3600.0,
                updated_at_unix: DAY + minute * 60,
                title: Some((*name).to_owned()),
                ..Default::default()
            },
        );
    }
    let path = root.join(format!("{revision}.json"));
    fs::write(
        &path,
        serde_json::to_vec(&document).expect("serialise history"),
    )
    .expect("history file");
    history::HistoryStore::open_test(path)
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_newer_history_replaces_only_the_rows_that_changed() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().expect("temporary history directory");
        let store =
            |revision: &str, files: &[(&str, f64, i64)]| history_of(root.path(), revision, files);
        let state = Rc::new(RefCell::new(PlayerState {
            history: store(
                "a",
                &[("One", 900.0, 3), ("Two", 900.0, 2), ("Three", 900.0, 1)],
            ),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder().build();
        window.set_default_size(900, 600);
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(20);
        let rows = || descendants_with_class(surface.history_host.upcast_ref(), "okp-history-row");
        let titles = |rows: &[gtk::Widget]| -> Vec<String> {
            rows.iter()
                .filter_map(|row| label_text_with_class(row, "okp-history-row-title"))
                .collect()
        };
        let state_of = |row: &gtk::Widget| label_text_with_class(row, "okp-history-progress-label");
        let first = rows();
        assert_eq!(titles(&first), ["One", "Two", "Three"]);
        let before = state_of(&first[0]);

        // The playing video moves on: its row shows it, and every row keeps its widgets.
        state.borrow_mut().history = store(
            "b",
            &[("One", 1800.0, 3), ("Two", 900.0, 2), ("Three", 900.0, 1)],
        );
        surface.mark_stale();
        surface.refresh_when_stale(&window, &state, Rc::clone(&toast));
        settle_main_loop(10);
        let second = rows();
        assert_eq!(titles(&second), ["One", "Two", "Three"]);
        assert_ne!(state_of(&second[0]), before);
        assert_eq!(second, first, "no row is rebuilt");

        // Another file was opened and one was removed: the rest stays.
        state.borrow_mut().history = store(
            "c",
            &[("New", 900.0, 4), ("One", 1800.0, 3), ("Three", 900.0, 1)],
        );
        surface.mark_stale();
        surface.refresh_when_stale(&window, &state, Rc::clone(&toast));
        settle_main_loop(10);
        let third = rows();
        assert_eq!(titles(&third), ["New", "One", "Three"]);
        assert_eq!([&third[1], &third[2]], [&second[0], &second[2]]);
        window.close();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn history_comes_back_scrolled_with_the_bar_that_belongs_to_it() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().expect("temporary history directory");
        let names: Vec<String> = (0..20).map(|i| format!("Film {i:02}")).collect();
        let store = |revision: &str, position: f64| {
            let files: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let position = if i == 0 { position } else { 900.0 };
                    (name.as_str(), position, 100 - i as i64)
                })
                .collect();
            history_of(root.path(), revision, &files)
        };
        let state = Rc::new(RefCell::new(PlayerState {
            history: store("a", 900.0),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder().build();
        window.set_default_size(700, 400);
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(40);
        assert!(!surface.history_scrolled.get());
        let page = surface
            .history_host
            .first_child()
            .and_downcast::<gtk::ScrolledWindow>()
            .expect("the page scrolls");
        page.vadjustment().set_value(200.0);
        assert!(surface.history_scrolled.get());

        surface.show_welcome();
        settle_main_loop(20);
        state.borrow_mut().history = store("b", 1800.0);
        surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(20);
        assert_eq!(page.vadjustment().value(), 200.0, "the place is kept");
        assert!(surface.history_scrolled.get(), "and the bar knows it");
        window.close();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn top_bar_drag_guard_ignores_interactive_controls_and_allows_empty_spacer() {
    on_gtk_thread(|| {
        let window = gtk::ApplicationWindow::builder().build();
        window.set_default_size(960, 540);
        let top_bar = crate::top_bar::TopBar::new(&window);
        top_bar.sync(IdlePage::Welcome, 960, false);
        window.set_child(Some(&top_bar.bar));
        window.present();
        settle_main_loop(40);

        let center_of = |w: &gtk::Widget| -> (f64, f64) {
            let point = w
                .compute_point(
                    &top_bar.bar,
                    &gtk::graphene::Point::new(w.width() as f32 / 2.0, w.height() as f32 / 2.0),
                )
                .expect("point inside top bar");
            (f64::from(point.x()), f64::from(point.y()))
        };
        let bar_widget: gtk::Widget = top_bar.bar.clone().upcast();
        for (_, tab) in &top_bar.tab_buttons {
            let w = tab.upcast_ref::<gtk::Widget>();
            assert!(w.is_visible() && w.width() > 0 && w.height() > 0);
            let (x, y) = center_of(w);
            assert!(
                window_drag_point_is_interactive(&bar_widget, x, y),
                "interactive widget must not start window drag: {w:?}"
            );
        }
        for w in [
            top_bar.command.entry.upcast_ref::<gtk::Widget>(),
            top_bar.more.button.upcast_ref::<gtk::Widget>(),
        ] {
            assert!(w.is_visible() && w.width() > 0 && w.height() > 0);
            let (x, y) = center_of(w);
            assert!(
                window_drag_point_is_interactive(&bar_widget, x, y),
                "interactive widget must not start window drag: {w:?}"
            );
        }
        // Empty center space between tabs and command field must allow window drag.
        let last_tab = top_bar
            .tab_buttons
            .last()
            .unwrap()
            .1
            .compute_bounds(&top_bar.bar)
            .unwrap();
        let cmd = top_bar.command.slot.compute_bounds(&top_bar.bar).unwrap();
        let gap_start = last_tab.x() + last_tab.width();
        assert!(cmd.x() > gap_start);
        assert!(!window_drag_point_is_interactive(
            &bar_widget,
            f64::from((gap_start + cmd.x()) / 2.0),
            f64::from(top_bar.bar.height()) * 0.5,
        ));

        window.close();
    });
}

#[test]
fn startup_launch_transitions_mpris_from_stopped_to_playing_and_paused() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv");
    assert!(
        fixture.is_file(),
        "integration media fixture must exist at {}",
        fixture.display()
    );

    let options = [
        ("vo".to_owned(), "null".to_owned()),
        ("ao".to_owned(), "null".to_owned()),
    ];
    let mut mpv = Mpv::new_with_options("no", &options)
        .expect("libmpv must be loadable for startup MPRIS test");
    mpv.start_event_pump_without_audio_devices();

    let state = Rc::new(RefCell::new(PlayerState {
        mpv: Some(mpv),
        ..PlayerState::default()
    }));
    let (mpris_controller, _commands, _signals) = create_mpris_controller();

    // Negative control: before startup launch is released, MPRIS must report Stopped.
    {
        let state_ref = state.borrow();
        let playback = state_ref.mpv.as_ref().map(Mpv::observed_playback_state);
        update_mpris_snapshot(
            &mpris_controller.snapshot,
            &mpris_controller.signals,
            &state_ref,
            playback,
        );
    }
    assert_eq!(
        mpris_controller.snapshot.lock().unwrap().playback_status(),
        "Stopped"
    );

    // Release a single-item startup launch through LaunchDelivery (window map + player ready).
    let startup = LaunchRequest::Args(LaunchArgs {
        items: vec![PlaylistItem::Local(fixture)],
        ..LaunchArgs::default()
    });
    let delivery: LaunchDeliveryGate = Rc::new(RefCell::new(
        launch_args::LaunchDelivery::with_startup(startup),
    ));
    mark_startup_window_mapped(&delivery, &state);
    // Still Stopped before player readiness releases the launch.
    assert!(!has_loaded_media(&state));

    mark_startup_player_ready(&delivery, &state);
    assert!(
        has_loaded_media(&state),
        "startup launch must populate current_file asynchronously without blocking"
    );

    // Wait for libmpv FileLoaded and verify MPRIS transitions to Playing.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_file_loaded = false;
    while Instant::now() < deadline {
        {
            let state_ref = state.borrow();
            let mpv = state_ref.mpv.as_ref().expect("mpv active");
            for event in mpv.take_lifecycle_events() {
                if matches!(event, okp_mpv::MpvEvent::FileLoaded { .. }) {
                    saw_file_loaded = true;
                }
            }
            let playback = Some(mpv.observed_playback_state());
            update_mpris_snapshot(
                &mpris_controller.snapshot,
                &mpris_controller.signals,
                &state_ref,
                playback,
            );
        }
        if saw_file_loaded
            && mpris_controller.snapshot.lock().unwrap().playback_status() == "Playing"
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_file_loaded,
        "startup launch must emit FileLoaded from libmpv"
    );
    assert_eq!(
        mpris_controller.snapshot.lock().unwrap().playback_status(),
        "Playing"
    );

    // Pause playback and verify MPRIS transitions to Paused.
    set_playback_paused(&state, true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        {
            let state_ref = state.borrow();
            let playback = state_ref
                .mpv
                .as_ref()
                .map(|mpv| mpv.observed_playback_state());
            update_mpris_snapshot(
                &mpris_controller.snapshot,
                &mpris_controller.signals,
                &state_ref,
                playback,
            );
        }
        if mpris_controller.snapshot.lock().unwrap().playback_status() == "Paused" {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        mpris_controller.snapshot.lock().unwrap().playback_status(),
        "Paused"
    );
}

fn write_test_silence_wav(path: &Path) {
    let sample_rate: u32 = 8_000;
    let num_samples: u32 = sample_rate; // 1.0 second
    let data_bytes: u32 = num_samples * 2; // 16-bit mono
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    bytes.resize(44 + data_bytes as usize, 0);
    fs::write(path, bytes).expect("test wav should be written");
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn the_timeline_preview_stands_above_the_timeline() {
    on_gtk_thread(|| {
        register_chrome_icons();
        let _css = AppStylesheet::install();
        let app = test_application();
        let window = gtk::ApplicationWindow::builder()
            .application(&app)
            .default_width(1200)
            .default_height(675)
            .build();
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let controls = build_controls(
            &window,
            Rc::new(RefCell::new(None)),
            state,
            Rc::new(Cell::new(false)),
            Rc::new(Cell::new(false)),
            Rc::new(StatusToast::new()),
            Rc::new(ChromeVisibility::new()),
        );
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        overlay.add_overlay(&controls_bar(&controls));
        attach_seek_preview(&overlay, &controls);
        window.set_child(Some(&overlay));
        window.present();
        settle_main_loop(40);

        let preview = &controls.seek_hover_preview;
        let x = f64::from(controls.seek.width()) / 2.0;
        preview.show(&controls.seek, x, "03:02", Some("A chapter"), None);
        // The card at its tallest: with a frame.
        preview.thumbnail.set_visible(true);
        preview.position_at_anchor();
        settle_main_loop(10);

        let card = preview.content.compute_bounds(&overlay).unwrap();
        let timeline = controls.seek.compute_bounds(&overlay).unwrap();
        assert!(card.height() > 90.0, "the frame is laid out: {card:?}");
        assert!(
            card.y() + card.height() <= timeline.y(),
            "the card covers the timeline: {card:?} over {timeline:?}"
        );
        window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn osc_media_info_button_opens_media_information_for_youtube_playback_and_stays_disabled_when_idle()
{
    on_gtk_thread(|| {
        register_chrome_icons();
        let _css = AppStylesheet::install();
        let app = test_application();
        let window = gtk::ApplicationWindow::builder()
            .application(&app)
            .default_width(1000)
            .default_height(240)
            .build();
        let root = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let window_bounds = Rc::new(RefCell::new(None));
        let updating_seek = Rc::new(Cell::new(false));
        let updating_volume = Rc::new(Cell::new(false));
        let status_toast = Rc::new(StatusToast::new());
        let chrome = Rc::new(ChromeVisibility::new());
        let controls = build_controls(
            &window,
            window_bounds,
            Rc::clone(&state),
            updating_seek,
            updating_volume,
            Rc::clone(&status_toast),
            chrome,
        );
        let bar = controls_bar(&controls);
        window.set_child(Some(&bar));
        window.present();
        settle_main_loop(40);

        let info_buttons = descendants_with_class(bar.upcast_ref(), "okp-media-info-button");
        assert_eq!(
            info_buttons.len(),
            1,
            "OSC bar must expose a directly visible Video Details / Media Information button"
        );
        let info_button = info_buttons[0]
            .clone()
            .downcast::<gtk::Button>()
            .expect("media info control must be a gtk::Button");
        assert!(
            info_button.has_css_class("okp-osc-slot-media-info"),
            "media info button must carry the okp-osc-slot-media-info slot class"
        );
        assert!(
            info_button.is_visible()
                && info_button.is_mapped()
                && info_button.width() > 0
                && info_button.height() > 0,
            "media info button must be visible and allocated in the OSC bar"
        );

        // Negative control: idle state keeps the button insensitive and never opens the window.
        assert!(
            !info_button.is_sensitive(),
            "media info button must start insensitive when no media is loaded"
        );
        open_media_info_window(&window, &state, Rc::clone(&status_toast));
        settle_main_loop(10);
        assert!(
            existing_companion_window(&state, CompanionWindowKind::MediaInfo).is_none(),
            "idle player must not open Media Information window"
        );

        // Active YouTube playback: load real media into libmpv with a YouTube watch URL,
        // enable the control as playback poll does, and click the visible button.
        let wav_path = root.path().join("youtube-sample.wav");
        write_test_silence_wav(&wav_path);
        let mut mpv = Mpv::new().expect("libmpv is required");
        mpv.start_event_pump();
        mpv.load_file(&wav_path).expect("sample clip should load");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while mpv.observed_media_info().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            mpv.observed_media_info().is_some(),
            "libmpv must report observed_media_info for loaded media"
        );
        {
            let mut st = state.borrow_mut();
            st.mpv = Some(mpv);
            st.current_url = Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned());
        }
        info_button.set_sensitive(true);
        assert!(info_button.is_sensitive());
        assert_eq!(
            info_button.icon_name().as_deref(),
            Some("okp-dialog-information-symbolic")
        );
        assert!(
            info_button
                .tooltip_text()
                .as_deref()
                .is_some_and(|t| t.contains("Video Details") && t.ends_with("(I)")),
            "tooltip must advertise Video Details and its I shortcut, got {:?}",
            info_button.tooltip_text()
        );

        info_button.emit_clicked();
        settle_main_loop(30);

        let info_window = existing_companion_window(&state, CompanionWindowKind::MediaInfo)
            .expect("clicking the visible OSC Media Info button must open Media Information");
        assert!(
            info_window.is_visible(),
            "Media Information companion window must be visible after clicking the OSC button"
        );

        close_companion_windows(&state);
        window.close();
    });
}
