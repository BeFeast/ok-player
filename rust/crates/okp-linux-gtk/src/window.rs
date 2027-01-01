use super::*;

use okp_core::osc_overflow::OscControlId;

#[cfg(test)]
pub(crate) fn parse_launch_args_from(args: impl Iterator<Item = std::ffi::OsString>) -> LaunchArgs {
    let cwd = env::current_dir().ok();
    parse_launch_args_from_cwd(args, cwd.as_deref())
}

pub(crate) fn parse_launch_args_from_cwd(
    args: impl Iterator<Item = std::ffi::OsString>,
    cwd: Option<&Path>,
) -> LaunchArgs {
    let args = args.collect::<Vec<_>>();
    let utf8_args = args
        .iter()
        .filter_map(|arg| arg.to_str())
        .collect::<Vec<_>>();
    let parsed = launch_args::parse(&utf8_args);
    let mut launch = LaunchArgs {
        play_on: utf8_args
            .iter()
            .take_while(|arg| **arg != "--")
            .find_map(|arg| arg.strip_prefix(okp_core::play_on::ARGUMENT))
            .map(str::to_owned),
        directives: LaunchDirectives {
            resume_seconds: parsed.resume_seconds,
            subtitle: parsed.sub,
            audio: parsed.audio,
        },
        ..LaunchArgs::default()
    };

    let mut named: Vec<PlaylistItem> = parsed
        .files
        .into_iter()
        .filter_map(|text| launch_text_arg(&text, cwd))
        .collect();

    // Preserve non-UTF-8 POSIX paths. The portable parser intentionally handles strings only;
    // raw filesystem arguments still follow the existing path classification in the shell.
    let mut options = true;
    for arg in args {
        if arg == "--" {
            options = false;
        } else if arg.to_str().is_none()
            && (!options || !arg.as_encoded_bytes().starts_with(b"-"))
            && !ok_player_uri::is_link(&arg)
        {
            named.push(PlaylistItem::Local(absolute_arg(arg.into(), cwd)));
        }
    }

    launch.explicit = !named.is_empty();

    // A file named with `..` would have other History entries than the same file opened elsewhere.
    // All are asked together: there is no window yet, and their disk may be silent.
    let local = named.iter_mut().filter_map(|item| match item {
        PlaylistItem::Local(path) => Some(path),
        PlaylistItem::Url(_) => None,
    });
    let wait = okp_core::parent_steps::wait(cfg!(test));
    okp_core::parent_steps::drop_parent_steps(local, wait);
    for item in named {
        match item {
            PlaylistItem::Local(path) => add_launch_path_arg(&mut launch, path),
            url => push_unique_playlist_item(&mut launch.items, url),
        }
    }

    launch
}

fn launch_text_arg(text: &str, cwd: Option<&Path>) -> Option<PlaylistItem> {
    // A command line carrying an ok-player: link never reaches this parser (see
    // `command_line_launch`). Should one arrive here anyway it is dropped before the URL/path
    // branches, so a link is never mistaken for a stream URL and handed to the engine.
    if ok_player_uri::is_link(std::ffi::OsStr::new(text)) {
        return None;
    }
    if media_formats::is_playable_url(Some(text)) {
        return Some(PlaylistItem::Url(text.to_owned()));
    }
    let path = file_uri_path(text).unwrap_or_else(|| absolute_arg(text.into(), cwd));
    Some(PlaylistItem::Local(path))
}

pub(crate) fn file_uri_path(text: &str) -> Option<PathBuf> {
    text.strip_prefix("file://")?;
    gtk::gio::File::for_uri(text).path()
}

fn absolute_arg(path: PathBuf, cwd: Option<&Path>) -> PathBuf {
    match cwd {
        Some(cwd) if path.is_relative() => cwd.join(path),
        _ => path,
    }
}

pub(crate) fn add_launch_path_arg(launch: &mut LaunchArgs, path: PathBuf) {
    if is_subtitle_path(&path) {
        add_unique_launch_subtitle(launch, path);
    } else if is_playlist_path(&path) {
        if !launch.playlists.iter().any(|existing| existing == &path) {
            launch.playlists.push(path);
        }
    } else if is_media_path(&path) {
        push_unique_playlist_item(&mut launch.items, PlaylistItem::Local(path));
    }
}

pub(crate) fn add_unique_launch_subtitle(launch: &mut LaunchArgs, path: PathBuf) {
    if !launch.subtitles.iter().any(|existing| existing == &path) {
        launch.subtitles.push(path);
    }
}

pub(crate) fn push_unique_playlist_item(items: &mut Vec<PlaylistItem>, item: PlaylistItem) {
    if !items.iter().any(|existing| existing == &item) {
        items.push(item);
    }
}

/// What one command line asks of the player.
pub(crate) enum CommandLineLaunch {
    /// Files, URLs and switches, parsed as always.
    Args(LaunchArgs),
    /// A command line carrying an `ok-player:` link: the link alone, or a launch rejected
    /// because the link came with other arguments (then no switch on it is honoured).
    Link(LinkLaunch),
}

/// Read a command line (the arguments after the program name). The launch shape is checked
/// first: an argument list that contains an `ok-player:` link is a link launch or a rejected
/// one, and only an argument list without one reaches the ordinary parser, whose `cwd` is
/// therefore never joined to a link's path.
pub(crate) fn command_line_launch(
    args: Vec<std::ffi::OsString>,
    cwd: Option<&Path>,
    startup_id: Option<String>,
) -> CommandLineLaunch {
    match ok_player_uri::launch_shape(&args) {
        ok_player_uri::LaunchShape::NoLink => {
            CommandLineLaunch::Args(parse_launch_args_from_cwd(args.into_iter(), cwd))
        }
        // `launch_shape` only returns a token that uses the scheme, which always parses to
        // some request; the fallback keeps even an impossible miss from opening anything.
        ok_player_uri::LaunchShape::Link(text) => CommandLineLaunch::Link(
            LinkLaunch::from_text(&text, LinkOrigin::CommandLine, startup_id.clone())
                .unwrap_or_else(|| {
                    LinkLaunch::rejected_launch(ok_player_uri::Reason::InvalidCharacter, startup_id)
                }),
        ),
        ok_player_uri::LaunchShape::Rejected(reason) => {
            CommandLineLaunch::Link(LinkLaunch::rejected_launch(reason, startup_id))
        }
    }
}

/// The startup-notification id a launching process handed over in its command line's platform
/// data (`activation-token` on Wayland, `desktop-startup-id` on X11).
pub(crate) fn startup_id_from_platform_data(data: Option<&glib::Variant>) -> Option<String> {
    let data = glib::VariantDict::new(Some(data?));
    ["activation-token", "desktop-startup-id"]
        .into_iter()
        .find_map(|key| data.lookup::<String>(key).ok().flatten())
        .filter(|id| !id.is_empty())
}

pub(crate) fn build_window(app: &gtk::Application, launch: CommandLineLaunch) -> AppRuntime {
    apply_gtk_theme_preview();
    // Before any widget exists: the chrome's icons come out of the binary, and
    // the icon theme has to know that before it resolves its first name (#731).
    register_chrome_icons();
    install_css();

    let identity = AppIdentity::linux();
    let state = Rc::new(RefCell::new(PlayerState::default()));
    if let Some(folder) = crate::history::viewing_directory() {
        let mut choices =
            okp_core::jellyfin::SubtitleChoices::at(folder.join("jellyfin-subtitles.json"));
        choices.avoid_waiting_for_index();
        state.borrow_mut().server_film.memory = okp_core::jellyfin::SubtitleMemory::new(choices);
    }
    {
        let mut state = state.borrow_mut();
        state.karaoke = karaoke::ShellKaraoke::from_settings(&state.settings);
        state.signed_appimage = crate::signed_appimage::AppImageUpdates::detect();
        let external_cookies = state.settings.youtube_external_cookies();
        state
            .replay_cache
            .set_youtube_cookies(external_cookies.as_ref());
        state.url_resolver.set_external_cookies(external_cookies);
        state.url_resolver.enable_managed_tools();
        state.url_resolver.enable_guest_start();
    }
    let retention = state.borrow().settings.history_retention();
    match state
        .borrow_mut()
        .history
        .prune_older_than_persisted(retention.days())
    {
        Ok(removed) if removed > 0 => {
            eprintln!(
                "Pruned {removed} history items using {} retention",
                retention.label()
            );
        }
        Ok(_) => {}
        Err(error) => eprintln!("Failed to apply history retention on launch: {error}"),
    }
    // Visual smoke hook for the private welcome state. Private session is transient by
    // design, so this changes only the in-memory session and never writes a setting.
    if env::var_os("OKP_PRIVATE_SESSION_ON_STARTUP").is_some() {
        set_private_session(&mut state.borrow_mut(), true);
    }
    if !state.borrow().private_session {
        let store = state.borrow().server_film.memory.choices.storage_handle();
        std::thread::spawn(move || {
            if let Err(error) = store.reconcile_stored_subtitles(false) {
                eprintln!("Could not reconcile stored Jellyfin subtitles: {error}");
            }
        });
    }
    let (explicit, play_on) = match &launch {
        CommandLineLaunch::Args(args) => (args.explicit, args.play_on.as_deref()),
        CommandLineLaunch::Link(_) => (true, None),
    };
    crate::queue_resume::begin_queue_resume(&state, explicit);
    crate::queue_resume::begin_play_on(&mut state.borrow_mut(), explicit, play_on);
    apply_playback_settings_defaults(&state);
    let auto_check_updates = state.borrow().settings.auto_check_updates()
        && env::var_os("OKP_SKIP_UPDATE_CHECK").is_none();
    let updating_seek = Rc::new(Cell::new(false));
    let updating_volume = Rc::new(Cell::new(false));
    let status_toast = Rc::new(StatusToast::new());
    let update_surface = persistent_update_surface(Rc::clone(&state), Rc::clone(&status_toast));
    let chrome = Rc::new(ChromeVisibility::new());
    let (mpris_controller, mpris_commands, mpris_signals) = create_mpris_controller();
    start_mpris_service(mpris_controller.clone(), mpris_signals);

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(&identity.name)
        .default_width(1280)
        .default_height(800)
        .decorated(false)
        .build();
    if state.borrow().play_on.is_some() {
        let input = gtk::EventControllerLegacy::new();
        input.set_propagation_phase(gtk::PropagationPhase::Capture);
        let input_state = Rc::clone(&state);
        input.connect_event(move |_, event| {
            if matches!(
                event.event_type(),
                gdk::EventType::KeyPress
                    | gdk::EventType::ButtonPress
                    | gdk::EventType::TouchBegin
                    | gdk::EventType::Scroll
            ) {
                input_state.borrow_mut().play_on = None;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(input);
    }
    if let Some((w, h)) = env::var("OKP_WINDOW_SIZE")
        .ok()
        .and_then(|raw| {
            let (w, h) = raw.trim().split_once('x')?;
            Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?))
        })
        .filter(|(w, h)| *w >= 320 && *h >= 240)
    {
        window.set_default_size(w, h);
    } else if env::var_os("OKP_NARROW_COMMAND_PREVIEW").is_some() {
        window.set_default_size(440, 520);
    }
    window.add_css_class("okp-player-window");
    window_frame::custom_title(&window);
    apply_compact_accessibility_classes(&window);
    window.set_icon_name(Some(LINUX_ICON_NAME));
    let aspect_resize_state = AspectResizeState::new();
    let window_bounds = track_player_window_bounds(&window, &aspect_resize_state);
    // The shell is rounded while windowed and square while maximized or
    // fullscreen; the retained EGL plane below it has to switch with it, or a
    // square black corner shows through the rounding (#778).
    // GTK names the property `fullscreened`, not `fullscreen`: subscribing to the
    // latter silently never fires, so the mask would stay cut into a fullscreen
    // plane. The rest of this file's fullscreen listeners already use the right
    // name; this one is kept in step with them deliberately.
    for state_property in ["maximized", "fullscreened"] {
        let radius_state = Rc::clone(&state);
        window.connect_notify_local(Some(state_property), move |window, _| {
            mpv_bridge::sync_native_plane_corner_radius(
                &radius_state,
                mpv_bridge::shell_corner_radius(window),
            );
        });
    }
    {
        let tiled_state = Rc::clone(&state);
        window.connect_realize(move |window| {
            let Some(toplevel) = window
                .surface()
                .and_then(|surface| surface.downcast::<gdk::Toplevel>().ok())
            else {
                return;
            };
            let apply_tiled = {
                let win = window.clone();
                let tiled_state = Rc::clone(&tiled_state);
                move |toplevel: &gdk::Toplevel| {
                    let s = toplevel.state();
                    let tiled = s.intersects(
                        gdk::ToplevelState::TILED
                            | gdk::ToplevelState::TOP_TILED
                            | gdk::ToplevelState::RIGHT_TILED
                            | gdk::ToplevelState::BOTTOM_TILED
                            | gdk::ToplevelState::LEFT_TILED,
                    );
                    if tiled {
                        win.add_css_class("is-tiled");
                    } else {
                        win.remove_css_class("is-tiled");
                    }
                    mpv_bridge::sync_native_plane_corner_radius(
                        &tiled_state,
                        mpv_bridge::shell_corner_radius(&win),
                    );
                }
            };
            apply_tiled(&toplevel);
            toplevel.connect_state_notify(move |toplevel| apply_tiled(toplevel));
        });
    }
    connect_aspect_resize_shift(&window, &aspect_resize_state);
    connect_resize_authority(&window, &aspect_resize_state);

    let (video_host, renderer_mode) =
        VideoHost::for_display(&gtk::prelude::WidgetExt::display(&window));
    state.borrow_mut().renderer_mode = renderer_mode;
    if video_host.is_native() {
        window.add_css_class("okp-native-video");
    }

    let initial_appearance = resolve_live_appearance(&state.borrow().settings);
    css::apply_palette_css(initial_appearance);
    if initial_appearance.is_dark() {
        window.add_css_class("is-dark");
    } else {
        window.add_css_class("is-light");
    }
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("okp-root");
    if initial_appearance.is_dark() {
        overlay.add_css_class("is-dark");
    } else {
        overlay.add_css_class("is-light");
    }
    if video_host.is_native() {
        overlay.add_css_class("okp-native-video");
    }
    if !playback_animations_enabled() {
        overlay.add_css_class("is-reduced-motion");
    }

    let controls = build_controls(
        &window,
        Rc::clone(&window_bounds),
        Rc::clone(&state),
        Rc::clone(&updating_seek),
        Rc::clone(&updating_volume),
        Rc::clone(&status_toast),
        Rc::clone(&chrome),
    );
    let control_bar = controls_bar(&controls);
    let window_chrome = build_player_window_chrome(&window, Rc::clone(&status_toast));
    sync_player_window_chrome_fullscreen(&window_chrome, &window);
    let empty_surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&status_toast));
    {
        let surface = empty_surface.clone();
        let state = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        let prepared = Cell::new(false);
        window.connect_map(move |window| {
            if prepared.replace(true) {
                return;
            }
            let surface = surface.clone();
            let window = window.clone();
            let state = Rc::clone(&state);
            let toast = Rc::clone(&toast);
            glib::timeout_add_local_once(PREPARE_PAGES_AFTER, move || {
                surface.prepare_pages(&window, &state, toast);
            });
        });
    }
    empty_surface.apply_theme_classes(initial_appearance.is_dark());
    watch_system_settings_theme(window.upcast_ref(), Rc::clone(&state));
    crate::music_scene::install(&empty_surface, &state);
    {
        // Back to browsing, on the page it was left on: a film opened from History goes
        // back to History. The video keeps playing underneath and docks into the bar.
        let browse_surface = empty_surface.clone();
        let browse_window = window.clone();
        let browse_state = Rc::clone(&state);
        let browse_toast = Rc::clone(&status_toast);
        window_chrome.browse_button.connect_clicked(move |_| {
            browse_surface.open_browse(
                browse_surface.browse_return_page(),
                &browse_window,
                Rc::clone(&browse_state),
                Rc::clone(&browse_toast),
            );
        });
        // Escape takes the same way back while a video owns the window (see `keyboard.rs`).
        let browse_action = gtk::gio::SimpleAction::new(BROWSE_ACTION, None);
        browse_action.set_enabled(false);
        let action_button = window_chrome.browse_button.clone();
        let panel = controls.up_next_revealer.clone();
        let panel_fade = controls.side_panel_fade_revealer.clone();
        let panel_toggle = controls.chapters_button.clone();
        let panel_peer = controls.up_next_button.clone();
        let panel_visible = Rc::clone(&controls.side_panel_user_visible);
        let panel_pinned = Rc::clone(&controls.side_panel_pinned);
        let panel_chrome = Rc::clone(&chrome);
        browse_action.connect_activate(move |_, _| {
            // An open drawer is what Escape dismisses first.
            if panel_visible.get() {
                set_side_panel_user_visible(
                    &panel,
                    &panel_fade,
                    &panel_toggle,
                    &panel_visible,
                    &panel_pinned,
                    &panel_chrome,
                    false,
                );
                panel_peer.remove_css_class("is-selected");
                return;
            }
            action_button.emit_clicked();
        });
        window.add_action(&browse_action);
        // While Home/History/Music/Library is shown its own top bar owns the strip: the
        // window chrome keeps only the window controls (see `set_surface_owns_top`).
        let owns_chrome = window_chrome.clone();
        owns_chrome.set_surface_owns_top(empty_surface.widget().can_target());
        empty_surface
            .widget()
            .connect_notify_local(Some("can-target"), move |revealer, _| {
                owns_chrome.set_surface_owns_top(revealer.can_target());
            });
        // Wire Keep on top in the top bar's More menu to the window's pin state.
        let pin_state = window_chrome.always_on_top_state();
        let pin_window = window.clone();
        let pin_toast = Rc::clone(&status_toast);
        let pin_surface = empty_surface.clone();
        empty_surface
            .top_bar
            .more
            .set_checks(state.borrow().private_session, pin_state.get());
        empty_surface
            .top_bar
            .more
            .keep_on_top
            .connect_clicked(move |_| {
                let next = !pin_state.get();
                match set_window_always_on_top(&pin_window, next) {
                    AlwaysOnTopResult::Applied => {
                        pin_state.set(next);
                        pin_toast.show(if next {
                            "Window pinned on top"
                        } else {
                            "Window unpinned"
                        });
                    }
                    AlwaysOnTopResult::Unavailable => {
                        pin_toast.show("Keep on top is managed by your desktop compositor");
                    }
                }
                pin_surface
                    .top_bar
                    .more
                    .set_checks(pin_surface.private_session.get(), pin_state.get());
            });
        // Wire Up Next in the now-playing chip's context menu.
        let chip_surface = empty_surface.clone();
        let chip_up_next_btn = controls.up_next_button.clone();
        empty_surface
            .top_bar
            .chip
            .up_next
            .connect_clicked(move |_| match chip_surface.chip_kind.get() {
                ChipKind::Music => {
                    chip_surface.show_now_playing();
                    chip_surface.set_music_queue_open(true);
                }
                ChipKind::Video | ChipKind::ParkedVideo => {
                    chip_surface.close_browse();
                    chip_up_next_btn.emit_clicked();
                }
            });
        // Ctrl+K focuses the top bar's command field from anywhere in the window.
        let cmd_keys = gtk::EventControllerKey::new();
        cmd_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let cmd_surface = empty_surface.clone();
        let cmd_window = window.clone();
        let cmd_state = Rc::clone(&state);
        let cmd_toast = Rc::clone(&status_toast);
        cmd_keys.connect_key_pressed(move |controller, key, keycode, modifiers| {
            let press = key_press(controller, key, keycode, modifiers);
            let ctrl_only = modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && !modifiers.contains(gdk::ModifierType::ALT_MASK)
                && !modifiers.contains(gdk::ModifierType::SUPER_MASK);
            if ctrl_only
                && modifiers.contains(gdk::ModifierType::SHIFT_MASK)
                && press.key() == Some("b")
            {
                crate::feedback::open(&cmd_window, &cmd_state);
                return glib::Propagation::Stop;
            }
            if ctrl_only && press.key() == Some("k") {
                if !cmd_surface.widget().can_target() {
                    cmd_surface.open_browse(
                        cmd_surface.browse_return_page(),
                        &cmd_window,
                        Rc::clone(&cmd_state),
                        Rc::clone(&cmd_toast),
                    );
                }
                cmd_surface.top_bar.command.focus();
                return glib::Propagation::Stop;
            }
            // Ctrl+O opens a file from anywhere, beside whatever key Open File is bound to:
            // it is the chord the menu names when the binding is still the bare letter.
            if ctrl_only
                && !modifiers.contains(gdk::ModifierType::SHIFT_MASK)
                && press.key() == Some("o")
                && press
                    .action(&active_shortcut_bindings(&cmd_state.borrow().settings))
                    .is_none()
            {
                open_media_dialog(&cmd_window, Rc::clone(&cmd_state), Rc::clone(&cmd_toast));
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(cmd_keys);
    }
    {
        let refresh_overlay = overlay.clone();
        let refresh_surface = empty_surface.clone();
        let refresh_window = window.clone();
        let refresh_timeline = controls.timeline_rail.clone();
        let refresh_volume = controls.volume.clone();
        state.borrow_mut().appearance_refresh = Some(Rc::new(move |resolved| {
            let is_dark = resolved.is_dark();
            refresh_surface.apply_theme_classes(is_dark);
            sync_root_theme_classes(
                &refresh_overlay,
                refresh_overlay.has_css_class("has-video-scrim"),
                is_dark,
            );
            if is_dark {
                refresh_window.add_css_class("is-dark");
                refresh_window.remove_css_class("is-light");
            } else {
                refresh_window.add_css_class("is-light");
                refresh_window.remove_css_class("is-dark");
            }
            refresh_timeline.queue_draw();
            refresh_volume.queue_draw();
            refresh_overlay.queue_draw();
        }));
    }
    let lyrics_surface = build_lyrics_surface(
        Rc::clone(&state),
        LyricsQueueTarget {
            panel_toggle: controls.chapters_button.clone(),
            up_next_tab: controls.up_next_tab.clone(),
            panel_visible: Rc::clone(&controls.side_panel_user_visible),
            panel_mode: Rc::clone(&controls.side_panel_mode),
        },
    );
    let media_state_overlay =
        MediaStateOverlay::new(&window, Rc::clone(&state), Rc::clone(&status_toast));
    let xray_overlay = crate::xray::XRayOverlay::new(
        Rc::clone(&state),
        Rc::clone(&chrome),
        Rc::clone(&status_toast),
    );
    {
        let xray_toggle = Rc::clone(&xray_overlay);
        window_chrome.xray_button.connect_clicked(move |_| {
            xray_toggle.toggle();
        });
    }
    let scribe_popover =
        connect_scribe_button(&window_chrome.scribe_button, &window, &state, &status_toast);
    let settings = state
        .borrow()
        .settings
        .path()
        .parent()
        .map(Path::to_path_buf);
    if let Some(directory) = settings.filter(|directory| !directory.as_os_str().is_empty()) {
        connect_scribe_jobs(&state, directory, &status_toast);
    }
    connect_popover_chrome_pin(&scribe_popover, Rc::clone(&chrome));
    {
        let fb_win = window.clone();
        let fb_state = Rc::clone(&state);
        window_chrome.feedback_button.connect_clicked(move |_| {
            crate::feedback::open(&fb_win, &fb_state);
        });
    }
    {
        let xray_keys = gtk::EventControllerKey::new();
        xray_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let xray_for_key = Rc::clone(&xray_overlay);
        xray_keys.connect_key_pressed(move |controller, key, keycode, modifiers| {
            let ctrl_shift = modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && modifiers.contains(gdk::ModifierType::SHIFT_MASK)
                && !modifiers.contains(gdk::ModifierType::ALT_MASK)
                && !modifiers.contains(gdk::ModifierType::SUPER_MASK);
            if ctrl_shift && key_press(controller, key, keycode, modifiers).key() == Some("j") {
                xray_for_key.toggle();
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape && xray_for_key.is_visible() {
                xray_for_key.hide();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(xray_keys);
    }
    xray_overlay.close_when_shown(empty_surface.widget());
    {
        let xray_weak = Rc::downgrade(&xray_overlay);
        let btn_weak = window_chrome.xray_button.downgrade();
        let state_ref = Rc::clone(&state);
        glib::timeout_add_local(Duration::from_millis(450), move || {
            let (Some(xray), Some(btn)) = (xray_weak.upgrade(), btn_weak.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let (url, pos) = {
                let st = state_ref.borrow();
                (
                    st.current_url.clone(),
                    st.mpv
                        .as_ref()
                        .and_then(|m| m.observed_playback_state().time_pos),
                )
            };
            let available = url
                .as_deref()
                .is_some_and(okp_core::jellyfin::is_direct_play);
            if btn.is_visible() != available {
                btn.set_visible(available);
            }
            xray.sync_source(url.as_deref(), pos);
            glib::ControlFlow::Continue
        });
    }
    chrome.set_child(&control_bar);
    for widget in window_chrome.auto_hide_widgets() {
        chrome.add_linked_motion_widget(widget);
    }
    for widget in window_chrome.persistent_widgets() {
        chrome.add_persistent_widget(widget);
    }
    chrome.add_linked_revealer(&controls.up_next_revealer);

    overlay.set_child(Some(video_host.widget()));
    // Visual smoke hook: Xvfb cannot present the libmpv GL frame reliably on every
    // renderer, so deterministic bright/dark planes exercise chrome legibility while
    // real media remains loaded underneath to drive the production visibility state.
    if let Some(mode) = env::var_os("OKP_PLAYBACK_FRAME_PREVIEW") {
        let preview = gtk::DrawingArea::new();
        let color = if mode.eq_ignore_ascii_case("bright") {
            (0.957, 0.961, 0.965)
        } else if mode.eq_ignore_ascii_case("light") {
            (0.55, 0.59, 0.64)
        } else {
            (0.031, 0.035, 0.043)
        };
        preview.set_draw_func(move |_, cr, width, height| {
            cr.set_source_rgb(color.0, color.1, color.2);
            cr.rectangle(0.0, 0.0, f64::from(width), f64::from(height));
            let _ = cr.fill();
        });
        preview.set_halign(gtk::Align::Fill);
        preview.set_valign(gtk::Align::Fill);
        preview.set_hexpand(true);
        preview.set_vexpand(true);
        let compact_preview = env::var_os("OKP_START_COMPACT").is_some();
        let narrow_command_preview = env::var_os("OKP_NARROW_COMMAND_PREVIEW").is_some();
        if !compact_preview && !narrow_command_preview {
            preview.set_size_request(1120, 680);
        }
        preview.set_can_target(false);
        overlay.add_overlay(&preview);
        overlay.set_measure_overlay(&preview, !compact_preview);
    }
    let picture_cover = picture_cover::PictureCover::new(&state);
    overlay.add_overlay(picture_cover.widget());
    state.borrow_mut().picture_cover = Some(picture_cover);
    overlay.add_overlay(empty_surface.widget());
    // The lyrics surface sits above the (audio-black) video plane but below the window chrome, the
    // OSC, and the side panel, so those stay on top and interactive while lyrics play underneath.
    overlay.add_overlay(lyrics_surface.widget());
    // Playback state sits above video/lyrics but below chrome and toasts. Only
    // the non-modal error card captures input; paused/loading leave the canvas usable.
    overlay.add_overlay(media_state_overlay.widget());
    overlay.add_overlay(window_chrome.widget());
    controls.jump_ahead.stand_clear_of(&xray_overlay.revealer);
    let skip_intro = crate::skip_intro::SkipIntro::new(&state);
    for panel in [&xray_overlay.revealer, &controls.up_next_revealer] {
        skip_intro.stand_clear_of(panel);
    }
    overlay.add_overlay(&xray_overlay.revealer);
    overlay.add_overlay(chrome.widget());
    overlay.add_overlay(controls.jump_ahead.widget());
    overlay.add_overlay(skip_intro.widget());
    overlay.add_overlay(&controls.up_next_revealer);
    attach_seek_preview(&overlay, &controls);
    controls
        .volume
        .attach_readout_overlay(&overlay, &controls.osc_bar);
    let resize_handles = build_player_resize_handles(&window, &aspect_resize_state);
    let compact_mode = CompactMode::build(
        &window,
        CompactModeInputs {
            state: Rc::clone(&state),
            status_toast: Rc::clone(&status_toast),
            chrome: &chrome,
            window_chrome: &window_chrome,
            controls: &controls,
            empty_surface: &empty_surface,
            resize_handles: resize_handles.clone(),
        },
    );
    for compact_overlay in compact_mode.overlays() {
        overlay.add_overlay(compact_overlay);
    }
    overlay.add_overlay(&update_surface);
    overlay.add_overlay(status_toast.widget());
    install_resize_frame(&window, &overlay, &resize_handles);
    let diagnostic_resize_handles = resize_handles;
    chrome.add_cursor_widget(&overlay);
    connect_chrome_activity(&overlay, Rc::clone(&chrome));

    let startup_request = match launch {
        CommandLineLaunch::Args(launch_args) => {
            let choice = state.borrow_mut().last_choice.arrives();
            LaunchRequest::Arrived(choice, Box::new(LaunchRequest::Args(launch_args)))
        }
        // The cold start presents the window itself; a later present needs no token.
        CommandLineLaunch::Link(link) => {
            let mut link = link.without_startup_id();
            link.arrive(&mut state.borrow_mut());
            LaunchRequest::Link(link)
        }
    };
    let launch_delivery: LaunchDeliveryGate = Rc::new(RefCell::new(
        launch_args::LaunchDelivery::with_startup(startup_request),
    ));
    state.borrow_mut().link_dispatch = Some(LinkDispatch::for_window(
        &window,
        Rc::clone(&status_toast),
        Rc::clone(&launch_delivery),
    ));
    let mapped_launch = Rc::clone(&launch_delivery);
    let mapped_state = Rc::clone(&state);
    window.connect_map(move |_| mark_startup_window_mapped(&mapped_launch, &mapped_state));
    state.borrow_mut().presentation_recorder = PresentationRecorder::from_env(video_host.backend());
    if env::var_os("OKP_PRESENT_EXERCISE").is_some() {
        state.borrow_mut().presentation_exercise = Some(Default::default());
    }
    let player_launch = Rc::clone(&launch_delivery);
    connect_mpv(&video_host, &window, Rc::clone(&state), player_launch);
    let suppress_video_click = connect_player_window_move(&overlay, &window);
    connect_video_clicks(
        video_host.widget(),
        &window,
        Rc::clone(&state),
        Rc::clone(&suppress_video_click),
    );
    connect_compact_video_interactions(
        video_host.widget(),
        &window,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        suppress_video_click,
    );
    connect_player_context_menu(
        &overlay,
        &window,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        Rc::clone(&chrome),
        PlayerCommandReach {
            play: controls.play_button.clone(),
            screenshot: controls.screenshot_button.clone(),
            fullscreen: controls.fullscreen_button.clone(),
            chapters: controls.chapters_button.clone(),
            window_bounds: Rc::clone(&window_bounds),
        },
    );
    connect_drop(&window, Rc::clone(&state), empty_surface.clone());
    connect_keyboard(
        &window,
        empty_surface.clone(),
        Rc::clone(&state),
        Rc::clone(&status_toast),
        Rc::clone(&chrome),
        Rc::clone(&skip_intro),
    );
    connect_mpris_commands(
        &window,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        mpris_commands,
    );
    crate::remote_control::connect(
        &window,
        &state,
        &status_toast,
        Arc::clone(&mpris_controller.snapshot),
    );
    std::thread::spawn(okp_core::jellyfin::remove_left_behind_subtitles);
    let closing =
        connect_progress_persistence(app, &window, Rc::clone(&state), Rc::clone(&launch_delivery));
    // Visual smoke hook: render the Chapters/Up Next side panel with representative
    // fixture rows so its layout can be screenshot-tested without loaded media.
    // `OKP_OPEN_SIDE_PANEL_ON_STARTUP=up-next` previews the queue; `=bookmarks`
    // previews the user-authored section; `=up-next-empty`
    // previews the PRD §2.6 single-URL / short-queue state (now-playing pin + the
    // "Add files" affordance); `=chapters-empty` previews the no-duration empty
    // state; `=intervals` previews the metadata-less interval fallback and explicit
    // Detect chapters action; `=intervals-unavailable` previews its resolved no-engine
    // state; any other value previews embedded Chapters.
    if let Some(value) = env::var_os("OKP_OPEN_SIDE_PANEL_ON_STARTUP") {
        let bright_substrate = env::var_os("OKP_SIDE_PANEL_PREVIEW_SUBSTRATE")
            .is_some_and(|value| value.eq_ignore_ascii_case("bright"));
        empty_surface.set_preview_substrate(bright_substrate);
        let (mode, snapshot) = if value.eq_ignore_ascii_case("up-next") {
            (SidePanelMode::UpNext, side_panel_preview_sample())
        } else if value.eq_ignore_ascii_case("bookmarks") {
            (SidePanelMode::Chapters, side_panel_bookmarks_sample())
        } else if value.eq_ignore_ascii_case("up-next-empty") {
            (SidePanelMode::UpNext, side_panel_empty_up_next_sample())
        } else if value.eq_ignore_ascii_case("chapters-empty") {
            (SidePanelMode::Chapters, side_panel_empty_chapters_sample())
        } else if value.eq_ignore_ascii_case("intervals-unavailable") {
            let mut snapshot = side_panel_interval_preview_sample();
            snapshot.chapters_view = sample_chapters_view(
                &snapshot,
                None,
                &[742.0],
                chapter_math::ChapterDetection::Unavailable,
            );
            (SidePanelMode::Chapters, snapshot)
        } else if value.eq_ignore_ascii_case("intervals") {
            (
                SidePanelMode::Chapters,
                side_panel_interval_preview_sample(),
            )
        } else {
            (SidePanelMode::Chapters, side_panel_preview_sample())
        };
        open_side_panel_preview(&controls, &state, &chrome, mode, snapshot);
    }
    // Visual smoke hook: render the audio lyrics overlay with a representative sheet so its layout
    // and active-line state can be screenshot-tested without loaded media.
    // `OKP_OPEN_LYRICS_ON_STARTUP=plain` previews untimed lyrics and `=empty` the no-lyrics state;
    // any other value previews the synced sheet with a live highlight.
    if let Some(value) = env::var_os("OKP_OPEN_LYRICS_ON_STARTUP") {
        let mode = if value.eq_ignore_ascii_case("plain") {
            LyricsPreviewMode::Plain
        } else if value.eq_ignore_ascii_case("empty") {
            LyricsPreviewMode::Empty
        } else {
            LyricsPreviewMode::Synced
        };
        lyrics_surface.open_preview(&state, mode);
    }
    // Visual smoke hook: pop the seek-bar hover tooltip with a representative timecode
    // and chapter so the timeline tooltip's timecode-only fallback can be screenshot-
    // tested without loaded media or a generated thumbnail.
    if env::var_os("OKP_OPEN_SEEK_PREVIEW_ON_STARTUP").is_some() {
        empty_surface.set_preview_substrate(false);
        chrome.set_has_media(true);
        chrome.show_persistently();
        open_seek_preview(&controls);
    }
    let more_popover_preview = env::var_os("OKP_OPEN_MORE_POPOVER_ON_STARTUP").map(|_| {
        chrome.set_has_media(true);
        chrome.show_persistently();
        controls.more_button.clone()
    });
    let volume_preview = env::var_os("OKP_VOLUME_PREVIEW").map(|mode| {
        chrome.set_has_media(true);
        chrome.pin();
        (controls.volume.clone(), mode.to_string_lossy().into_owned())
    });
    // No Wayland client can be asked where its window is, so an input harness has to be
    // told. Under OKP_DEBUG_INTERACTIONS the shell reports the toplevel, the video plane
    // and the chrome planes it must avoid; everything else here stays untouched.
    connect_geometry_diagnostics(
        &window,
        GeometrySurfaces {
            video: video_host.widget().clone(),
            // Bottom to top, in the same order the root overlay stacks these surfaces, so
            // the reported owner of a point is the widget that will receive the press.
            chrome: [
                (
                    "welcome",
                    empty_surface.widget().clone().upcast::<gtk::Widget>(),
                ),
                ("lyrics", lyrics_surface.widget().clone().upcast()),
                ("media-state", media_state_overlay.widget().clone().upcast()),
                ("titlebar", window_chrome.widget().clone().upcast()),
                ("osc", chrome.widget().clone().upcast()),
                ("up-next", controls.up_next_revealer.clone().upcast()),
                (
                    "side-panel",
                    controls.side_panel_fade_revealer.clone().upcast(),
                ),
            ]
            .into_iter()
            .chain(compact_mode.diagnostic_planes())
            .chain([
                ("update", update_surface.clone().upcast()),
                ("toast", status_toast.widget().clone().upcast()),
            ])
            .map(|(name, widget)| (name.to_owned(), widget))
            .chain(
                diagnostic_resize_handles
                    .into_iter()
                    .enumerate()
                    .map(|(index, handle)| (format!("resize-handle-{index}"), handle.upcast())),
            )
            .collect(),
            // The Continue-watching shelf is rebuilt whenever the welcome model changes, so
            // its cards are resolved per snapshot. Reporting them is what lets a headless
            // check assert the shelf is a uniform grid instead of a text-shaped row (#702).
            // The rest of the idle canvas is reported for the same reason: a headless check
            // can only assert that nothing is cropped at a narrow width if it can see where
            // each part of the surface ended up (#716).
            nested: vec![
                // The lyrics surface's online lookup button (Look up online, Try again,
                // Cancel), so a headless check presses the real button.
                NestedPlanes {
                    host: "lyrics",
                    prefix: "lyrics-action",
                    css_class: "okp-lyrics-action",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "recent-card",
                    css_class: "okp-continue-item",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "recents-more",
                    css_class: "okp-home-section-link",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-headline",
                    css_class: "okp-lead-title",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-subtitle",
                    css_class: "okp-lead-meta",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-shelf",
                    css_class: "okp-continue-shelf",
                },
                // Continue, then Recently played: whether one covers the other.
                NestedPlanes {
                    host: "welcome",
                    prefix: "home-section",
                    css_class: "okp-home-section",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-actions",
                    css_class: "okp-lead-actions",
                },
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-footer",
                    css_class: "okp-topbar",
                },
                // Search / command control and the overflow menu in the top bar: every
                // browse-bar action must stay inside narrow windows without clipping.
                NestedPlanes {
                    host: "welcome",
                    prefix: "idle-footer-button",
                    css_class: "okp-topbar-control",
                },
                // The playback chrome, for the same reason: a headless check can
                // only assert the OSC reflows at a narrow width if it can see the
                // pill and every control still in it (#729). Collapsed controls
                // are unmapped, so they simply stop being reported.
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-pill",
                    css_class: "okp-controls",
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-slot",
                    css_class: okp_core::osc_overflow::SLOT_CSS_CLASS,
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-play",
                    css_class: OscControlId::Play.slot_css_class(),
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-timeline",
                    css_class: OscControlId::Timeline.slot_css_class(),
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-volume",
                    css_class: OscControlId::Volume.slot_css_class(),
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-media-info",
                    css_class: crate::osc_bar::MEDIA_INFO_SLOT_CSS_CLASS,
                },
                NestedPlanes {
                    host: "osc",
                    prefix: "osc-overflow",
                    css_class: OscControlId::Overflow.slot_css_class(),
                },
                // The always-on-top control. Reporting it is what lets a harness press
                // the real button instead of guessing at titlebar coordinates.
                NestedPlanes {
                    host: "titlebar",
                    prefix: "window-pin",
                    css_class: "okp-player-window-pin",
                },
                // The Chapters panel Detect chapters row, so headless smokes press the real
                // action after the window fits to the video instead of guessing from width.
                NestedPlanes {
                    host: "side-panel",
                    prefix: "chapters-detect",
                    css_class: "okp-detect-row",
                },
            ],
        },
    );
    connect_state_poll(
        &window,
        Rc::clone(&state),
        controls,
        StatePollContext {
            updating_seek: Rc::clone(&updating_seek),
            chrome: Rc::clone(&chrome),
            compact_mode,
            window_chrome,
            root_surface: overlay.clone(),
            subtitle_position_snapshot: Rc::new(Cell::new(None)),
            empty_surface: empty_surface.clone(),
            lyrics_surface,
            media_state_overlay,
            skip_intro,
            window_bounds,
            mpris_snapshot: Arc::clone(&mpris_controller.snapshot),
            mpris_signals: mpris_controller.signals.clone(),
        },
    );

    crate::held_buttons::keep_presses_until_release(&window);

    // Deterministic smoke hook for the load-time resize guard. The production
    // path reaches the same state through the caption button/window manager.
    if env::var_os("OKP_START_FULLSCREEN").is_some() {
        request_fullscreen(&window, &state, true);
        window.fullscreen();
    } else if env::var_os("OKP_START_MAXIMIZED").is_some() {
        window.maximize();
    }
    // File-association and CLI launches use the normal GTK application lifecycle: map the
    // primary window first, then release the payload once the media engine is ready. This keeps
    // playback from starting behind an unmapped or transparent toplevel on GNOME/Wayland.
    window.present();
    // A download run offers to install itself; an installed or updated run replaces the stock
    // legacy launcher icon (#1332).
    crate::appimage_install::migrate_launcher_on_startup();
    crate::appimage_install::offer_install_on_startup(&window);
    if let Some(more_button) = more_popover_preview {
        // Test-only mapped-anchor poll, symmetric with the volume preview below.
        // GtkMenuButton::popup is a no-op until its anchor is mapped.
        let preview_attempts = Rc::new(Cell::new(0_u8));
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if more_button.is_mapped() {
                more_button.popup();
                return glib::ControlFlow::Break;
            }
            let attempts = preview_attempts.get().saturating_add(1);
            preview_attempts.set(attempts);
            if attempts >= 50 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
    open_clip_export_after_load_for_tests(&window, &state, &status_toast);
    start_save_video_after_load_for_tests(&window, &state, &status_toast);
    crate::load_steps::start_main_loop_watchdog();
    if let Some(path) = env::var_os("OKP_SAVED_SCREENSHOT_TOAST_PREVIEW") {
        let preview_toast = Rc::clone(&status_toast);
        // A cold software-rendered X11 window can map before its first frame is painted.
        // Delay this test-only state until the canvas is stable so visual evidence includes it.
        glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            preview_toast.show_saved_screenshot(&PathBuf::from(path));
        });
    } else if let Some(message) = env::var_os("OKP_STATUS_TOAST_MESSAGE_PREVIEW") {
        let preview_toast = Rc::clone(&status_toast);
        // Same delay rationale as the saved-screenshot preview above: this renders an ordinary
        // toast message so a long one can be reviewed for width bounding without playback.
        glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            preview_toast.show(&message.to_string_lossy());
        });
    } else if env::var_os("OKP_OSD_PREVIEW_ON_STARTUP").is_some() {
        let preview_toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(500), move || {
            preview_toast.show("Volume 72%");
        });
    }
    if let Some((volume, mode)) = volume_preview {
        // Calling GtkPopover::popup before its anchor is mapped is a no-op, which made the
        // deterministic volume captures compare two closed states. Wait for the real anchor with
        // a bounded test-only poll instead of relying on launch timing.
        let preview_anchor = volume.widget().clone();
        let preview_attempts = Rc::new(Cell::new(0_u8));
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if preview_anchor.is_mapped() {
                volume.open_preview(&mode);
                return glib::ControlFlow::Break;
            }
            let attempts = preview_attempts.get().saturating_add(1);
            preview_attempts.set(attempts);
            if attempts >= 50 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
    if let Ok(page) = env::var("OKP_OPEN_PAGE_ON_STARTUP") {
        let surface = empty_surface.clone();
        let parent = window.clone();
        let state = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(350), move || match page.as_str() {
            "library" => surface.show_library(),
            "movies" => {
                surface.library.open_collection("movies");
                surface.show_library();
            }
            "music" => surface.show_music(),
            "now" => surface.show_now_playing(),
            "now-queue" => {
                surface.show_now_playing();
                surface.set_music_queue_open(true);
            }
            "history" => surface.show_history(&parent, state, toast),
            "home-movies" => {
                let surf = surface.clone();
                glib::timeout_add_local_once(Duration::from_millis(3200), move || {
                    surf.scroll_welcome_to(900.0);
                });
            }
            _ => {}
        });
    }
    if env::var_os("OKP_OPEN_HISTORY_ON_STARTUP").is_some() {
        let history_surface = empty_surface.clone();
        let history_parent = window.clone();
        let history_state = Rc::clone(&state);
        let history_toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            history_surface.show_history(&history_parent, history_state, history_toast);
        });
    }
    if env::var_os("OKP_OPEN_SETTINGS_ON_STARTUP").is_some() {
        let settings_parent = window.clone();
        let settings_state = Rc::clone(&state);
        let settings_toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            open_settings_window(&settings_parent, settings_state, settings_toast);
        });
    }
    // Deterministic visual smoke hook for the active-query and matching-cue
    // states. The production entry loads and indexes on its background path;
    // this hook supplies an in-memory fixture so screenshot tests do not depend
    // on a desktop file chooser or launch timing.
    if env::var_os("OKP_OPEN_SUBTITLE_SEARCH_ON_STARTUP").is_some() {
        let search_parent = window.clone();
        let search_state = Rc::clone(&state);
        let search_toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            open_subtitle_search_preview(&search_parent, search_state, search_toast);
        });
    }
    // Visual smoke hook: render the Media Information companion window with
    // representative fixture data so it can be screenshot-tested without media.
    if env::var_os("OKP_OPEN_MEDIA_INFO_ON_STARTUP").is_some() {
        if let Some(substrate) = env::var_os("OKP_MEDIA_INFO_PREVIEW_SUBSTRATE") {
            empty_surface.set_preview_substrate(substrate.eq_ignore_ascii_case("bright"));
        }
        let info_parent = window.clone();
        let info_state = Rc::clone(&state);
        let info_toast = Rc::clone(&status_toast);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            show_media_info_window(
                &info_parent,
                &info_state,
                &media_info_sheet(&media_info_preview_from_env(), None),
                info_toast,
            );
        });
    }
    // The install kind is resolved off the main thread — the package-ownership
    // question costs a subprocess — and the startup check follows it, because
    // what a check means depends on how this copy was installed.
    start_install_kind_probe(
        Rc::clone(&state),
        Rc::clone(&status_toast),
        auto_check_updates && state.borrow().signed_appimage.is_none(),
    );
    if let Some(updates) = state.borrow().signed_appimage.as_ref() {
        updates.attach(&window, &state, &status_toast);
        updates.confirm_startup();
    }
    AppRuntime {
        window,
        state,
        launch_delivery,
        closing,
    }
}

#[derive(Clone)]
pub(crate) enum VideoHost {
    Native {
        area: gtk::DrawingArea,
        container: gtk::Stack,
        auto_fallback: bool,
    },
    Gtk(gtk::GLArea),
    Software(gtk::DrawingArea),
}

impl VideoHost {
    fn for_display(display: &gdk::Display) -> (Self, LinuxRendererMode) {
        let requested = env::var("OKP_VIDEO_BACKEND").unwrap_or_else(|_| "auto".to_owned());
        let wayland = is_wayland_display(display.type_().name());
        let startup_mode = linux_renderer_mode(false);
        if startup_mode.requires_software_surface() {
            if requested != "auto" && !requested.is_empty() {
                eprintln!(
                    "Ignoring OKP_VIDEO_BACKEND={requested}; no-DRI playback requires the libmpv software surface"
                );
            }
            return (Self::Software(software_video_area()), startup_mode);
        }
        let (use_native, mut auto_fallback) = match requested.as_str() {
            "gtk" | "gtk-glarea" => (false, false),
            "native" | "native-wayland-egl" if wayland => (true, false),
            "native" | "native-wayland-egl" => {
                eprintln!(
                    "Native Wayland/EGL video was requested on a non-Wayland display; using GtkGLArea"
                );
                (false, false)
            }
            "auto" | "" => (wayland, wayland),
            value => {
                eprintln!("Unknown OKP_VIDEO_BACKEND={value}; using the automatic backend");
                (wayland, wayland)
            }
        };
        // An explicit native plane cannot start without a DRI render device or
        // under forced software GL (#1174); take the automatic path instead of
        // dropping the launch item.
        let automatic = okp_core::linux_renderer::wayland_backend_uses_automatic_path(
            use_native,
            auto_fallback,
            use_native && wayland_vaapi_interop_allowed(),
        );
        if automatic && !auto_fallback {
            eprintln!(
                "Ignoring OKP_VIDEO_BACKEND={requested}; the native Wayland/EGL plane needs an accessible DRI render device and hardware GL"
            );
            auto_fallback = true;
        }

        // Without an accessible DRI device, automatic Wayland already falls
        // back from native EGL. GtkGLArea still uses the same software OpenGL
        // render API, which can present black while playback advances (#1167).
        let mode = linux_renderer_mode(auto_fallback);
        if mode.requires_software_surface() {
            eprintln!(
                "No accessible DRI device for automatic Wayland video; using libmpv software rendering"
            );
            return (Self::Software(software_video_area()), mode);
        }

        let host = if use_native {
            let area = gtk::DrawingArea::new();
            area.set_hexpand(true);
            area.set_vexpand(true);
            area.add_css_class("okp-video-plane");
            area.add_css_class("okp-native-video");
            let container = gtk::Stack::new();
            container.set_hexpand(true);
            container.set_vexpand(true);
            container.add_named(&area, Some("native-wayland-egl"));
            Self::Native {
                area,
                container,
                auto_fallback,
            }
        } else {
            Self::Gtk(gtk_video_area())
        };
        (host, mode)
    }

    pub(crate) fn widget(&self) -> &gtk::Widget {
        match self {
            Self::Native { container, .. } => container.upcast_ref(),
            Self::Gtk(area) => area.upcast_ref(),
            Self::Software(area) => area.upcast_ref(),
        }
    }

    pub(crate) fn is_native(&self) -> bool {
        matches!(self, Self::Native { .. })
    }

    pub(crate) fn backend(&self) -> okp_core::presentation_evidence::PresentationBackend {
        match self {
            Self::Native { .. } => {
                okp_core::presentation_evidence::PresentationBackend::NativeWaylandEgl
            }
            Self::Gtk(_) => okp_core::presentation_evidence::PresentationBackend::GtkGlArea,
            Self::Software(_) => {
                okp_core::presentation_evidence::PresentationBackend::LibMpvSoftware
            }
        }
    }
}

pub(crate) fn gtk_video_area() -> gtk::GLArea {
    let area = gtk::GLArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_auto_render(false);
    area.set_required_version(3, 2);
    area.add_css_class("okp-video-plane");
    area
}

pub(crate) fn software_video_area() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.add_css_class("okp-video-plane");
    area
}

pub(crate) fn track_player_window_bounds(
    window: &gtk::ApplicationWindow,
    aspect_resize_state: &AspectResizeState,
) -> Rc<RefCell<Option<PlayerWindowBounds>>> {
    let bounds = Rc::new(RefCell::new(None));
    let realize_bounds = Rc::clone(&bounds);
    let realize_resize = aspect_resize_state.clone();
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else {
            return;
        };
        let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() else {
            return;
        };
        let compute_bounds = Rc::clone(&realize_bounds);
        let compute_resize = realize_resize.clone();
        toplevel.connect_compute_size(move |toplevel, size| {
            let (width, height) = size.bounds();
            if width > 0 && height > 0 {
                let monitor = toplevel.display().monitor_at_surface(toplevel);
                let bounds_size = window_fit::WindowSize { width, height };
                let resize_work_area = monitor.as_ref().and_then(|monitor| {
                    window_fit::monitor_fit_work_area(monitor_geometry(monitor), Some(bounds_size))
                });
                compute_bounds.replace(Some(PlayerWindowBounds {
                    monitor,
                    size: bounds_size,
                }));
                compute_resize.work_area.set(resize_work_area);
            }
        });
    });
    bounds
}

pub(crate) fn current_player_work_area(
    window: &gtk::ApplicationWindow,
    reported_bounds: &RefCell<Option<PlayerWindowBounds>>,
) -> Option<window_fit::WindowRect> {
    current_player_fit_area(window, reported_bounds)
        .map(|(_, work_area, _)| work_area)
        .or_else(|| current_player_monitor(window).map(|(_, geometry)| geometry))
}

fn current_player_fit_area(
    window: &gtk::ApplicationWindow,
    reported_bounds: &RefCell<Option<PlayerWindowBounds>>,
) -> Option<(gdk::Monitor, window_fit::WindowRect, PlayerFitBoundsSource)> {
    let (monitor, monitor_geometry) = current_player_monitor(window)?;
    let reported = reported_bounds.borrow();
    let (reported_size, source) = match reported.as_ref() {
        Some(bounds) if bounds.monitor.as_ref() == Some(&monitor) => {
            (Some(bounds.size), PlayerFitBoundsSource::CurrentMonitor)
        }
        Some(bounds) if bounds.monitor.is_none() => {
            (Some(bounds.size), PlayerFitBoundsSource::Unbound)
        }
        Some(_) => (None, PlayerFitBoundsSource::StaleMonitorFallback),
        None => (None, PlayerFitBoundsSource::MissingFallback),
    };

    // A missing report or one associated with a previous monitor must not
    // stall a one-shot fit. The shared resolver falls back to this monitor's
    // geometry. Size-only reports use a conservative rectangle that is inside
    // every possible panel/dock origin and can never become a desktop union.
    let work_area = window_fit::monitor_fit_work_area(monitor_geometry, reported_size)?;
    Some((monitor, work_area, source))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayerFitBoundsSource {
    CurrentMonitor,
    Unbound,
    MissingFallback,
    StaleMonitorFallback,
}

impl PlayerFitBoundsSource {
    const fn label(self) -> &'static str {
        match self {
            Self::CurrentMonitor => "current-monitor",
            Self::Unbound => "unbound",
            Self::MissingFallback => "monitor-fallback-missing",
            Self::StaleMonitorFallback => "monitor-fallback-stale",
        }
    }
}

fn current_player_monitor(
    window: &gtk::ApplicationWindow,
) -> Option<(gdk::Monitor, window_fit::WindowRect)> {
    window.surface().and_then(|surface| {
        let monitor = surface.display().monitor_at_surface(&surface)?;
        let geometry = monitor_geometry(&monitor);
        (geometry.width > 0 && geometry.height > 0).then_some((monitor, geometry))
    })
}

fn monitor_geometry(monitor: &gdk::Monitor) -> window_fit::WindowRect {
    let geometry = monitor.geometry();
    window_fit::WindowRect {
        x: geometry.x(),
        y: geometry.y(),
        width: geometry.width(),
        height: geometry.height(),
    }
}

fn desktop_geometry(display: &gdk::Display) -> window_fit::WindowRect {
    let monitors = display.monitors();
    let desktop = (0..monitors.n_items())
        .filter_map(|index| monitors.item(index).and_downcast::<gdk::Monitor>())
        .map(|monitor| monitor.geometry())
        .reduce(|desktop, monitor| desktop.union(&monitor))
        .unwrap_or_else(|| gdk::Rectangle::new(0, 0, 0, 0));
    window_fit::WindowRect {
        x: desktop.x(),
        y: desktop.y(),
        width: desktop.width(),
        height: desktop.height(),
    }
}

/// `gdk_surface_destroy` also drops the reference its caller holds. The Rust handle drops that one
/// itself, so GDK is given a reference of its own.
fn destroy_popup_surface(surface: &gdk::Surface) {
    std::mem::forget(surface.clone());
    surface.destroy();
}

/// How long a fit waits for the compositor's answer about the room before it goes ahead without.
const FIT_ROOM_TIMEOUT: Duration = Duration::from_millis(250);

/// Ask how far a rectangle of `size` at the window's top-left corner has to move to be on the
/// monitor, and hand the answer to `done`.
///
/// A Wayland client is never told where its window is, but the compositor keeps popups on the
/// monitor and answers with their position relative to the window. The popup asked about here
/// never gets any content, so it is never shown, and it is removed once it has been answered.
/// GDK publishes the position in the popup's next layout, so the answer comes a frame later.
/// Returns `false`, without calling `done`, where nothing can be asked (X11, or a refused popup).
fn ask_shift_onto_monitor(
    window: &gtk::ApplicationWindow,
    size: window_fit::WindowSize,
    done: impl FnOnce(Option<window_fit::WindowPoint>) + 'static,
) -> bool {
    let Some(parent) = window.surface() else {
        return false;
    };
    if !is_wayland_display(parent.display().type_().name()) {
        return false;
    }
    // The surface also holds the shadow around the window.
    let (inset_x, inset_y) = window.surface_transform();
    let (left, top) = (inset_x.round() as i32, inset_y.round() as i32);
    let layout = gdk::PopupLayout::new(
        &gdk::Rectangle::new(left, top, 1, 1),
        gdk::Gravity::NorthWest,
        gdk::Gravity::NorthWest,
    );
    layout.set_anchor_hints(gdk::AnchorHints::SLIDE_X | gdk::AnchorHints::SLIDE_Y);
    let surface = gdk::Surface::new_popup(&parent, false);
    let answer = Rc::new(Cell::new(None));
    let laid_out = Rc::clone(&answer);
    surface.connect_layout(move |surface, _, _| {
        if let Some(popup) = surface.downcast_ref::<gdk::Popup>() {
            laid_out.set(Some(window_fit::WindowPoint {
                x: popup.position_x() - left,
                y: popup.position_y() - top,
            }));
        }
    });
    let presented = surface
        .downcast_ref::<gdk::Popup>()
        .is_some_and(|popup| popup.present(size.width, size.height, &layout));
    if !presented {
        destroy_popup_surface(&surface);
        return false;
    }
    let asked_at = Instant::now();
    let mut done = Some(done);
    glib::timeout_add_local(Duration::from_millis(5), move || {
        let gone = surface.is_destroyed();
        if answer.get().is_none() && !gone && asked_at.elapsed() < FIT_ROOM_TIMEOUT {
            return glib::ControlFlow::Continue;
        }
        if !gone {
            destroy_popup_surface(&surface);
        }
        if let Some(done) = done.take() {
            done(answer.get());
        }
        glib::ControlFlow::Break
    });
    true
}

pub(crate) fn player_window_fit_area_available(
    window: &gtk::ApplicationWindow,
    reported_bounds: &RefCell<Option<PlayerWindowBounds>>,
) -> bool {
    current_player_fit_area(window, reported_bounds).is_some()
}

pub(crate) fn current_player_scale(window: &gtk::ApplicationWindow) -> f64 {
    window
        .surface()
        .map(|surface| {
            // GTK 4.14+ exposes fractional surface scale as a property. Keep
            // the crate's GTK 4.10 floor by discovering it dynamically, with
            // the integer ceiling as the older-runtime fallback.
            let scale = if surface.find_property("scale").is_some() {
                surface.property::<f64>("scale")
            } else {
                f64::from(surface.scale_factor())
            };
            if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            }
        })
        .unwrap_or(1.0)
}

pub(crate) fn fit_player_window_to_video(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
    video: window_fit::WindowSize,
    request: PlayerWindowFitRequest,
) {
    fit_player_window(
        window,
        state,
        reported_bounds,
        video,
        request,
        FitRoom::Unknown,
    );
}

/// What is known about the room between the window's corner and the monitor's far edges.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FitRoom {
    /// Nobody has asked the compositor yet.
    Unknown,
    /// The compositor's answer; `None` when it gave none.
    Asked(Option<window_fit::WindowPoint>),
}

fn fit_player_window(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
    video: window_fit::WindowSize,
    request: PlayerWindowFitRequest,
    room: FitRoom,
) {
    let debug = env::var_os("OKP_DEBUG_WINDOW_FIT").is_some();
    // Existing pixel-redline smokes intentionally hold the canonical 1120x680
    // viewport. The dedicated main-window fit smoke leaves this unset and
    // exercises the production behavior with real media dimensions.
    if env::var_os("OKP_FIXED_VIEWPORT_SMOKE").is_some() {
        return;
    }
    if window.is_fullscreen() || window.is_maximized() {
        if debug {
            eprintln!(
                "window fit skipped: fullscreen={} maximized={}",
                window.is_fullscreen(),
                window.is_maximized()
            );
        }
        return;
    }

    let Some((monitor, work_area, bounds_source)) =
        current_player_fit_area(window, reported_bounds)
    else {
        if debug {
            eprintln!("window fit deferred: monitor workarea unavailable");
        }
        return;
    };
    let monitor_scale = current_player_scale(window);
    let Some(mut placement) = window_fit::fit_physical_video_to_work_area(
        video.width,
        video.height,
        monitor_scale,
        work_area,
    ) else {
        return;
    };
    // X11 moves the window with the fit. Wayland leaves its corner where it is, so the size is
    // settled here, before the one resize the viewer sees.
    let open_axes = window_fit::fit_axes_open_to_another_monitor(
        monitor_geometry(&monitor),
        desktop_geometry(&monitor.display()),
    );
    if room == FitRoom::Unknown && (open_axes.0 || open_axes.1) {
        let source_generation = state.borrow().source_generation;
        let fit_window = window.downgrade();
        let fit_state = Rc::clone(state);
        let fit_bounds = Rc::clone(reported_bounds);
        let asked = ask_shift_onto_monitor(window, placement.size, move |shift| {
            let Some(window) = fit_window.upgrade() else {
                return;
            };
            // The viewer may have closed the media, opened something else or entered compact
            // mode meanwhile.
            if fit_state.borrow().source_generation != source_generation
                || !has_loaded_media(&fit_state)
                || window_compact_mode_active(&window)
            {
                return;
            }
            let room = FitRoom::Asked(shift);
            fit_player_window(&window, &fit_state, &fit_bounds, video, request, room);
        });
        if asked {
            return;
        }
    }
    if let FitRoom::Asked(Some(shift)) = room {
        let size = window_fit::fit_from_fixed_corner(
            placement.size,
            current_client_size(window),
            shift,
            open_axes,
        );
        if debug {
            eprintln!(
                "window fit room: wanted={}x{} shift={},{} size={}x{}",
                placement.size.width,
                placement.size.height,
                shift.x,
                shift.y,
                size.width,
                size.height,
            );
        }
        placement = window_fit::WindowPlacement {
            size,
            position: window_fit::centered_position(size, work_area),
        };
    }

    if debug {
        eprintln!(
            "window fit request: video={}x{} scale={:.2} monitor={} monitor_geometry={}x{}+{},{} workarea={}x{}+{},{} window={}x{}+{},{} bounds_source={}",
            video.width,
            video.height,
            monitor_scale,
            monitor_log_token(&monitor),
            monitor.geometry().width(),
            monitor.geometry().height(),
            monitor.geometry().x(),
            monitor.geometry().y(),
            work_area.width,
            work_area.height,
            work_area.x,
            work_area.y,
            placement.size.width,
            placement.size.height,
            placement.position.x,
            placement.position.y,
            bounds_source.label(),
        );
    }
    // Take the reading before the window loses it. Only the first fit of a session records
    // anything, so a portrait file followed by a landscape one still returns to the one
    // geometry the user chose rather than to the portrait shape (#716).
    let remembered = state
        .borrow_mut()
        .pre_playback_geometry
        .observe_fit(window_fit::WindowSize {
            width: window.width(),
            height: window.height(),
        });
    if debug && remembered {
        eprintln!(
            "window fit remembers idle geometry: {}x{}",
            window.width(),
            window.height()
        );
    }
    window.set_default_size(placement.size.width, placement.size.height);
    move_resize_player_window_on_x11(window, placement.position, placement.size);
    if debug {
        eprintln!(
            "window fit configure: kind={} target={}x{}+{},{} mapped={}",
            request.label(),
            placement.size.width,
            placement.size.height,
            placement.position.x,
            placement.position.y,
            window.is_mapped(),
        );
    }
}

/// Give the window back the shape it had before the media that is now closed opened.
///
/// Fitting to media is deliberate, but the geometry it chooses belongs to that media; the
/// idle Continue-watching surface that follows it is a different surface with a different
/// shape, and inheriting a tall narrow portrait window left it cropped (#716). A window
/// the user has since made fullscreen or maximized is in a state chosen after the fit, so the
/// reading is dropped rather than applied underneath them. Compact mode is not such a state: it
/// exits by itself once media closes and puts back what it captured after the fit, so the reading
/// is kept and applied on the poll after that exit.
pub(crate) fn restore_idle_window_geometry(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
) {
    let debug = env::var_os("OKP_DEBUG_WINDOW_FIT").is_some();
    let restored = {
        let mut state = state.borrow_mut();
        if !state.pre_playback_geometry.is_pending() {
            return;
        }
        match state.pre_playback_geometry.idle_restore(
            window.is_fullscreen(),
            window.is_maximized(),
            window_compact_mode_active(window),
        ) {
            window_fit::IdleRestore::Nothing => return,
            window_fit::IdleRestore::Forget => {
                state.pre_playback_geometry.forget();
                if debug {
                    eprintln!(
                        "window fit idle restore skipped: fullscreen={} maximized={}",
                        window.is_fullscreen(),
                        window.is_maximized(),
                    );
                }
                return;
            }
            window_fit::IdleRestore::Wait => {
                if debug {
                    eprintln!("window fit idle restore deferred: compact mode has not exited yet");
                }
                return;
            }
            window_fit::IdleRestore::Restore => {}
        }
        state.pre_playback_geometry.take_for_idle()
    };
    let Some(size) = restored else {
        return;
    };

    window.set_default_size(size.width, size.height);
    // The fit centered the window on its work area; restoring the size around that same
    // center keeps the idle surface where the user is already looking instead of leaving it
    // hanging off an edge the smaller window fitted inside.
    if let Some(work_area) = current_player_work_area(window, reported_bounds) {
        move_resize_player_window_on_x11(
            window,
            window_fit::centered_position(size, work_area),
            size,
        );
    }
    if debug {
        eprintln!(
            "window fit idle restore: target={}x{}",
            size.width, size.height
        );
    }
}

pub(crate) fn monitor_log_token(monitor: &gdk::Monitor) -> String {
    let value = monitor
        .connector()
        .or_else(|| monitor.description())
        .or_else(|| monitor.model())
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    sanitize_monitor_log_token(&value)
}

pub(crate) fn sanitize_monitor_log_token(value: &str) -> String {
    let token = value
        .chars()
        .map(|character| {
            if character.is_whitespace() || character.is_control() {
                '-'
            } else {
                character
            }
        })
        .collect::<String>();
    if token.is_empty() {
        "unknown".to_owned()
    } else {
        token
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayerWindowFitRequest {
    Initial,
    Explicit,
}

impl PlayerWindowFitRequest {
    const fn label(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Explicit => "explicit",
        }
    }
}

pub(crate) fn fit_player_window_to_current_media(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
    status_toast: &StatusToast,
) {
    let (source_generation, video) = {
        let state = state.borrow();
        let Some(dimensions) = state.current_video_dimensions else {
            status_toast.show("Media dimensions are not available");
            return;
        };
        (
            state.source_generation,
            window_fit::WindowSize {
                width: dimensions.width,
                height: dimensions.height,
            },
        )
    };

    let compact = window_compact_mode_active(window);
    match window_fit::explicit_window_fit_action(
        true,
        window.is_fullscreen(),
        window.is_maximized() || compact,
    ) {
        window_fit::ExplicitWindowFitAction::Disabled => {
            status_toast.show("Media dimensions are not available");
        }
        window_fit::ExplicitWindowFitAction::FitWindowed => {
            fit_player_window_to_video(
                window,
                state,
                reported_bounds,
                video,
                PlayerWindowFitRequest::Explicit,
            );
            status_toast.show("Window fitted to media");
        }
        window_fit::ExplicitWindowFitAction::RestoreWindowedAndFit => {
            request_fullscreen(window, state, false);
            log_fullscreen_video_geometry(window, state, "fullscreen-request-leave-fit");
            window.unfullscreen();
            window.unmaximize();
            restore_compact_mode(window);
            schedule_explicit_player_window_fit(
                window,
                state,
                reported_bounds,
                source_generation,
                video,
            );
            status_toast.show("Restoring window and fitting to media");
        }
    }
}

fn schedule_explicit_player_window_fit(
    window: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
    source_generation: u64,
    video: window_fit::WindowSize,
) {
    let window = window.clone();
    let state = Rc::clone(state);
    let reported_bounds = Rc::clone(reported_bounds);
    let attempts = Rc::new(Cell::new(0_u8));
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if state.borrow().source_generation != source_generation {
            return glib::ControlFlow::Break;
        }

        if window.is_fullscreen() {
            window.unfullscreen();
        }
        if window.is_maximized() {
            window.unmaximize();
        }
        if window.is_fullscreen() || window.is_maximized() {
            let next = attempts.get().saturating_add(1);
            attempts.set(next);
            return if next < 40 {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            };
        }

        fit_player_window_to_video(
            &window,
            &state,
            &reported_bounds,
            video,
            PlayerWindowFitRequest::Explicit,
        );
        glib::ControlFlow::Break
    });
}

/// A command line a later process forwarded to this running instance.
///
/// A file-manager or CLI launch presents the window at once. A link presents (or explicitly
/// ends the desktop's startup notification) when the queue releases it, because whether it
/// comes forward depends on its action and on what is playing by then.
pub(crate) fn open_runtime_launch_args(runtime: &AppRuntime, launch: CommandLineLaunch) {
    if matches!(launch, CommandLineLaunch::Args(_)) {
        runtime.window.present();
    }
    deliver_command_line_launch(&runtime.launch_delivery, &runtime.state, launch);
}

/// The payload half of a forwarded command line: hand it to the ordered launch queue. Needs no
/// window, so the second-instance path can be driven before and after readiness.
pub(crate) fn deliver_command_line_launch(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    launch: CommandLineLaunch,
) {
    match launch {
        CommandLineLaunch::Args(launch_args) if launch_args.has_payload() => {
            deliver_launch_request(delivery, state, LaunchRequest::Args(launch_args));
        }
        CommandLineLaunch::Args(_) => {}
        CommandLineLaunch::Link(link) => {
            deliver_launch_request(delivery, state, LaunchRequest::Link(link));
        }
    }
}

/// Hand a launch forwarded by a later process to the ordered delivery queue. It can arrive before
/// this instance's engine exists, or while an earlier launch is still waiting for it, so it never
/// goes to the engine directly: it is applied once everything before it has been applied and the
/// player is ready.
pub(crate) fn deliver_launch_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    mut request: LaunchRequest,
) {
    if let LaunchRequest::Link(link) = &mut request {
        link.arrive(&mut state.borrow_mut());
    } else {
        if state.borrow().private_session {
            request = LaunchRequest::Private(Box::new(request));
        }
        let choice = state.borrow_mut().last_choice.arrives();
        request = LaunchRequest::Arrived(choice, Box::new(request));
    }
    // Another program asked for something, so a queue of the last start that is still being
    // read stays away even if this request opens nothing in the end. One that is on screen and
    // waits for its account goes only when something opens.
    state.borrow_mut().queue_resume.leave_unread();
    let released = {
        let mut delivery = delivery.borrow_mut();
        // Closing the window detaches the engine before the process quits. A launch forwarded
        // after that waits instead of being recorded as loaded with nothing to play it.
        if state.borrow().mpv.is_none() {
            delivery.mark_player_unavailable();
        }
        delivery.push(request)
    };
    apply_released_launch_requests(delivery, state, released);
}

/// Apply a request the delivery queue released, then every request it releases after it, one at a
/// time. The queue is not borrowed while a request is applied, so a launch that arrives meanwhile
/// is queued behind it rather than applied out of order.
pub(crate) fn apply_released_launch_requests(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    released: Option<ReleasedLaunchRequest>,
) {
    drive_released_launch_requests(
        delivery,
        state,
        released,
        launch_args::LAUNCH_APPLY_DEADLINE,
        apply_launch_request,
    );
}

/// Start applying one released request: [`LaunchApply::Applied`] when it was applied before
/// returning, [`LaunchApply::Pending`] when it finishes later and its completion acknowledges it
/// through `finish_launch_request`.
fn apply_launch_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    released: ReleasedLaunchRequest,
) -> LaunchApply {
    let launch_args::ReleasedLaunch { ticket, request } = released;
    match request {
        LaunchRequest::Args(launch_args) => {
            let accepted = apply_launch_args(state, &launch_args);
            if accepted && launch_args.items.is_empty() && !launch_args.playlists.is_empty() {
                wait_for_m3u_launch(state, delivery, ticket);
                return LaunchApply::Pending;
            }
            if !launch_args.explicit {
                state.borrow_mut().queue_resume.player_ready();
            }
            LaunchApply::Applied
        }
        LaunchRequest::Open(PlaylistItem::Local(path)) => {
            load_media_path(state, path);
            LaunchApply::Applied
        }
        LaunchRequest::Open(PlaylistItem::Url(url)) => {
            load_media_url(state, url);
            LaunchApply::Applied
        }
        LaunchRequest::Link(link) => start_link_request(delivery, state, ticket, link),
        LaunchRequest::Arrived(choice, request) => {
            // It gives way, as a link does, to what the viewer chose in the window while it waited for
            // its turn, unless it brings only subtitles, or nothing.
            if asks_for_media(&request) && state.borrow().last_choice.has_later_than(choice) {
                eprintln!(
                    "Launch request dropped: something was opened in the window after it arrived"
                );
                return LaunchApply::Applied;
            }
            let released = launch_args::ReleasedLaunch {
                ticket,
                request: *request,
            };
            // Only once it opens something: a list may be empty, and a path no media.
            opens_as(state, choice, || {
                apply_launch_request(delivery, state, released)
            })
        }
        LaunchRequest::Private(request) => {
            let released = launch_args::ReleasedLaunch {
                ticket,
                request: *request,
            };
            if state.borrow().private_session {
                return apply_launch_request(delivery, state, released);
            }
            crate::queue_resume::opens_late_from_private(&mut state.borrow_mut());
            open_from_private(state, || apply_launch_request(delivery, state, released))
        }
    }
}

fn asks_for_media(request: &LaunchRequest) -> bool {
    match request {
        LaunchRequest::Args(launch_args) => launch_args.has_media_payload(),
        LaunchRequest::Open(_) | LaunchRequest::Link(_) => true,
        LaunchRequest::Private(request) | LaunchRequest::Arrived(_, request) => {
            asks_for_media(request)
        }
    }
}

/// Hand released requests to `apply` one at a time. A request `apply` reports as pending holds
/// every later one until its completion reports it, or until `deadline` passes and the queue gives
/// up on it.
pub(crate) fn drive_released_launch_requests(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    mut released: Option<ReleasedLaunchRequest>,
    deadline: Duration,
    mut apply: impl FnMut(
        &LaunchDeliveryGate,
        &Rc<RefCell<PlayerState>>,
        ReleasedLaunchRequest,
    ) -> LaunchApply,
) {
    while let Some(request) = released {
        let ticket = request.ticket;
        released = match apply(delivery, state, request) {
            LaunchApply::Applied => delivery.borrow_mut().mark_applied(ticket),
            LaunchApply::Pending => {
                // The completion may already have reported it (or requeued it) by the time
                // the handler returns; only a request still in flight needs the deadline.
                if delivery.borrow().is_in_flight(ticket) {
                    give_up_on_launch_request_after(delivery, state, ticket, deadline);
                }
                None
            }
        };
    }
}

/// Report that a released request has been applied, then apply what the queue releases after it.
/// A ticket that is no longer in flight (reported already, or given up on at the deadline) changes
/// nothing, so a late or repeated completion cannot release a later request early.
pub(crate) fn finish_launch_request(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    ticket: launch_args::LaunchTicket,
) {
    if !delivery.borrow().is_in_flight(ticket) {
        return;
    }
    cancel_launch_deadline(state);
    let next = delivery.borrow_mut().mark_applied(ticket);
    apply_released_launch_requests(delivery, state, next);
}

pub(crate) fn cancel_launch_deadline(state: &Rc<RefCell<PlayerState>>) {
    let deadline = state.borrow_mut().launch_deadline.take();
    if let Some(deadline) = deadline {
        deadline.remove();
    }
}

fn give_up_on_launch_request_after(
    delivery: &LaunchDeliveryGate,
    state: &Rc<RefCell<PlayerState>>,
    ticket: launch_args::LaunchTicket,
    deadline: Duration,
) {
    let delivery = Rc::clone(delivery);
    let deadline_state = Rc::clone(state);
    let source = glib::timeout_add_local_once(deadline, move || {
        // This one-shot source removes itself. Forget its ID before the next launch can arm one.
        deadline_state.borrow_mut().launch_deadline.take();
        eprintln!(
            "Launch request unfinished after {} ms; releasing the next one",
            deadline.as_millis()
        );
        finish_launch_request(&delivery, &deadline_state, ticket);
    });
    state.borrow_mut().launch_deadline = Some(source);
}

pub(crate) fn sync_player_window_chrome_fullscreen(
    window_chrome: &PlayerWindowChrome,
    window: &gtk::ApplicationWindow,
) {
    // A fullscreen window has no frame to manage; the title and the way back stay.
    window_chrome.controls.set_visible(!window.is_fullscreen());

    let fullscreen_controls = window_chrome.controls.clone();
    window.connect_notify_local(Some("fullscreened"), move |window, _| {
        fullscreen_controls.set_visible(!window.is_fullscreen());
    });
}

impl PlayerWindowChrome {
    pub(crate) fn widget(&self) -> &gtk::Revealer {
        &self.revealer
    }

    /// Name what is playing in the top strip: the title and, under it, the chapter or the
    /// picture quality. An empty title hides the text and the way back to browsing.
    pub(crate) fn set_media(&self, title: &str, detail: &str) {
        let title = okp_core::shell_layout::presentation_title(title);
        if self.title_label.text() != title {
            self.title_label.set_text(title);
            self.title_label
                .set_tooltip_text((!title.is_empty()).then_some(title));
        }
        if self.detail_label.text() != detail {
            self.detail_label.set_text(detail);
            self.detail_label
                .set_tooltip_text((!detail.is_empty()).then_some(detail));
        }
        self.detail_label.set_visible(!detail.is_empty());
        let shown = !title.is_empty() && self.drag_zone.is_visible();
        self.browse_button.set_visible(shown);
        self.title_box.set_visible(shown);
    }

    /// Hand the top strip to the Home/History/Music/Library surface while it is shown.
    ///
    /// The chrome sits above that surface in the window overlay. With its full-width drag zone
    /// it covered the surface's own navigation, so every click there went to the window-move
    /// gesture instead. While the surface owns the window the chrome shrinks to the window
    /// controls at the right edge; the surface's bar provides the drag area.
    pub(crate) fn set_surface_owns_top(&self, owns: bool) {
        self.bar.set_visible(!owns);
        self.drag_zone.set_visible(!owns);
        if owns {
            self.browse_button.set_visible(false);
            self.title_box.set_visible(false);
        }
        let align = if owns {
            gtk::Align::End
        } else {
            gtk::Align::Fill
        };
        self.bar.set_halign(align);
        self.revealer.set_halign(align);
    }

    /// Draw only the window buttons the desktop leaves to the application.
    pub(crate) fn set_window_buttons(&self, buttons: okp_core::shell_layout::WindowButtons) {
        self.minimize_button.set_visible(buttons.minimize);
        self.maximize_button.set_visible(buttons.maximize);
        self.close_button.set_visible(buttons.close);
        if buttons.count() == 0 {
            self.controls.add_css_class("is-pin-only");
        } else {
            self.controls.remove_css_class("is-pin-only");
        }
    }

    pub(crate) fn auto_hide_widgets(&self) -> &[gtk::Widget] {
        &self.auto_hide_widgets
    }

    pub(crate) fn persistent_widgets(&self) -> &[gtk::Widget] {
        &self.persistent_widgets
    }

    pub(crate) fn always_on_top_state(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.always_on_top)
    }
}

pub(crate) fn build_player_window_chrome(
    window: &gtk::ApplicationWindow,
    status_toast: Rc<StatusToast>,
) -> PlayerWindowChrome {
    let revealer = gtk::Revealer::new();
    revealer.add_css_class("okp-top-chrome-motion");
    revealer.set_halign(gtk::Align::Fill);
    revealer.set_valign(gtk::Align::Start);
    revealer.set_transition_duration(0);
    revealer.set_transition_type(gtk::RevealerTransitionType::None);
    revealer.set_reveal_child(true);
    revealer.set_can_target(true);

    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("okp-window-chrome");
    bar.set_halign(gtk::Align::Fill);
    bar.set_valign(gtk::Align::Start);
    bar.set_margin_top(0);

    // Watching hides the browsing furniture: one way back, then what is playing. The button
    // sits outside the drag zone, directly in the bar, so a click on it is never seen by the
    // window-move gesture.
    let browse_button = gtk::Button::new();
    browse_button.add_css_class("okp-player-browse-button");
    browse_button.set_has_frame(false);
    browse_button.set_valign(gtk::Align::Center);
    browse_button.set_margin_start(10);
    browse_button.set_tooltip_text(Some("Browse while this keeps playing (Esc)"));
    browse_button.update_property(&[gtk::accessible::Property::Label("Browse")]);
    let browse_icon = gtk::Image::from_icon_name("okp-go-previous-symbolic");
    browse_icon.set_pixel_size(16);
    browse_button.set_child(Some(&browse_icon));
    browse_button.set_visible(false);
    bar.append(&browse_button);

    let drag_zone = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    drag_zone.add_css_class("okp-window-drag-zone");
    drag_zone.set_hexpand(true);
    drag_zone.set_can_target(true);

    let title_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    title_box.add_css_class("okp-player-title");
    title_box.set_valign(gtk::Align::Center);
    title_box.set_hexpand(true);
    title_box.set_visible(false);
    let title_label = gtk::Label::new(None);
    title_label.add_css_class("okp-player-title-text");
    title_label.set_xalign(0.0);
    title_label.set_width_chars(1);
    title_label.set_ellipsize(pango::EllipsizeMode::End);
    title_box.append(&title_label);
    let detail_label = gtk::Label::new(None);
    detail_label.add_css_class("okp-player-title-detail");
    detail_label.set_xalign(0.0);
    detail_label.set_width_chars(1);
    detail_label.set_ellipsize(pango::EllipsizeMode::End);
    detail_label.set_visible(false);
    title_box.append(&detail_label);
    drag_zone.append(&title_box);
    connect_player_window_drag(&drag_zone, window);
    bar.append(&drag_zone);

    let xray_button = gtk::Button::with_label("X-Ray");
    xray_button.add_css_class("okp-player-xray-button");
    xray_button.add_css_class("okp-top-chrome-motion");
    xray_button.set_has_frame(false);
    xray_button.set_valign(gtk::Align::Center);
    xray_button.set_margin_end(6);
    xray_button.set_tooltip_text(Some("X-Ray: Cast & Scenes (Ctrl+Shift+J)"));
    xray_button.set_visible(false);
    bar.append(&xray_button);

    let scribe_button = gtk::Button::new();
    scribe_button.add_css_class("okp-player-feedback-button");
    scribe_button.add_css_class("okp-top-chrome-motion");
    scribe_button.set_has_frame(false);
    scribe_button.set_valign(gtk::Align::Center);
    scribe_button.set_margin_end(6);
    scribe_button.set_visible(false);
    bar.append(&scribe_button);

    let feedback_button = gtk::Button::with_label("Feedback");
    feedback_button.add_css_class("okp-player-feedback-button");
    feedback_button.add_css_class("okp-top-chrome-motion");
    feedback_button.set_has_frame(false);
    feedback_button.set_valign(gtk::Align::Center);
    feedback_button.set_margin_end(6);
    feedback_button.set_tooltip_text(Some("Send Feedback (Ctrl+Shift+B)"));
    bar.append(&feedback_button);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    controls.add_css_class("okp-player-window-controls");
    controls.set_halign(gtk::Align::End);

    let transient_controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    transient_controls.add_css_class("okp-top-chrome-motion");
    transient_controls.add_css_class("okp-player-transient-window-controls");

    let pin = gtk::Button::from_icon_name("okp-view-pin-symbolic");
    pin.add_css_class("okp-player-window-control");
    pin.add_css_class("okp-player-window-pin");
    pin.set_has_frame(false);
    let pinned = Rc::new(Cell::new(false));
    connect_window_pin(&pin, window, Rc::clone(&pinned), Rc::clone(&status_toast));
    transient_controls.append(&pin);

    let minimize = player_window_control(WindowControlKind::Minimize, "Minimize");
    let minimize_window = window.clone();
    minimize.connect_clicked(move |_| minimize_window.minimize());
    transient_controls.append(&minimize);

    let maximize = player_window_control(WindowControlKind::Maximize, "Maximize");
    sync_player_maximize_icon(&maximize, window);
    let maximize_window = window.clone();
    let maximize_button = maximize.clone();
    maximize.connect_clicked(move |_| {
        if maximize_window.is_maximized() {
            maximize_window.unmaximize();
        } else {
            maximize_window.maximize();
        }
        sync_player_maximize_icon(&maximize_button, &maximize_window);
    });
    let notify_button = maximize.clone();
    window.connect_maximized_notify(move |window| {
        sync_player_maximize_icon(&notify_button, window);
    });
    transient_controls.append(&maximize);

    let close = player_window_control(WindowControlKind::Close, "Close");
    close.add_css_class("okp-player-window-close");
    let close_window = window.clone();
    close.connect_clicked(move |_| close_window.close());
    transient_controls.append(&close);
    controls.append(&transient_controls);

    bar.append(&controls);

    let scrim = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    scrim.add_css_class("okp-top-chrome-motion");
    scrim.add_css_class("okp-window-title-scrim");
    scrim.set_can_target(false);

    let chrome_surface = gtk::Overlay::new();
    chrome_surface.set_child(Some(&scrim));
    chrome_surface.add_overlay(&bar);
    revealer.set_child(Some(&chrome_surface));
    let chrome = PlayerWindowChrome {
        revealer,
        auto_hide_widgets: vec![
            scrim.upcast(),
            transient_controls.upcast(),
            browse_button.clone().upcast(),
            title_box.clone().upcast(),
            xray_button.clone().upcast(),
            scribe_button.clone().upcast(),
            feedback_button.clone().upcast(),
        ],
        persistent_widgets: Vec::new(),
        bar,
        drag_zone,
        controls,
        browse_button,
        xray_button,
        scribe_button,
        feedback_button,
        title_box,
        title_label,
        detail_label,
        minimize_button: minimize,
        maximize_button: maximize,
        close_button: close,
        always_on_top: pinned,
    };
    chrome.set_window_buttons(window_frame::application_window_buttons());
    chrome
}

#[repr(C)]
struct XDisplay {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
union XClientMessageData {
    longs: [libc::c_long; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XClientMessageEvent {
    type_: libc::c_int,
    serial: libc::c_ulong,
    send_event: libc::c_int,
    display: *mut XDisplay,
    window: libc::c_ulong,
    message_type: libc::c_ulong,
    format: libc::c_int,
    data: XClientMessageData,
}

#[repr(C)]
union XEvent {
    client_message: XClientMessageEvent,
    pad: [libc::c_long; 24],
}

unsafe extern "C" {
    fn gdk_x11_display_get_xdisplay(display: *mut gtk::gdk::ffi::GdkDisplay) -> *mut XDisplay;
    fn gdk_x11_surface_get_xid(surface: *mut gtk::gdk::ffi::GdkSurface) -> libc::c_ulong;
    fn XDefaultRootWindow(display: *mut XDisplay) -> libc::c_ulong;
    fn XInternAtom(
        display: *mut XDisplay,
        atom_name: *const libc::c_char,
        only_if_exists: libc::c_int,
    ) -> libc::c_ulong;
    fn XSendEvent(
        display: *mut XDisplay,
        window: libc::c_ulong,
        propagate: libc::c_int,
        event_mask: libc::c_long,
        event: *mut XEvent,
    ) -> libc::c_int;
    fn XMoveResizeWindow(
        display: *mut XDisplay,
        window: libc::c_ulong,
        x: libc::c_int,
        y: libc::c_int,
        width: libc::c_uint,
        height: libc::c_uint,
    ) -> libc::c_int;
    fn XResizeWindow(
        display: *mut XDisplay,
        window: libc::c_ulong,
        width: libc::c_uint,
        height: libc::c_uint,
    ) -> libc::c_int;
    fn XTranslateCoordinates(
        display: *mut XDisplay,
        src_window: libc::c_ulong,
        dest_window: libc::c_ulong,
        src_x: libc::c_int,
        src_y: libc::c_int,
        dest_x: *mut libc::c_int,
        dest_y: *mut libc::c_int,
        child: *mut libc::c_ulong,
    ) -> libc::c_int;
    fn XQueryPointer(
        display: *mut XDisplay,
        window: libc::c_ulong,
        root_return: *mut libc::c_ulong,
        child_return: *mut libc::c_ulong,
        root_x: *mut libc::c_int,
        root_y: *mut libc::c_int,
        win_x: *mut libc::c_int,
        win_y: *mut libc::c_int,
        mask_return: *mut libc::c_uint,
    ) -> libc::c_int;
    fn XFlush(display: *mut XDisplay) -> libc::c_int;
    fn XDefaultScreen(display: *mut XDisplay) -> libc::c_int;
    fn XDisplayWidth(display: *mut XDisplay, screen: libc::c_int) -> libc::c_int;
    fn XDisplayHeight(display: *mut XDisplay, screen: libc::c_int) -> libc::c_int;
}

/// How many X11 pixels one GTK application pixel is on this display (#719).
///
/// GTK reports its own integer surface scale, but under Xwayland at a fractional desktop
/// scale that is 1 while the X server works in physical pixels, so a request built from
/// the GTK scale lands 1/1.5 of the size and position it was meant to be. The X root
/// window and the monitors GDK reports cover the same desktop, one in X pixels and one in
/// application pixels, so their ratio is the factor that actually applies. When the two
/// rectangles disagree between axes (a panned or partially covered root) the ratio says
/// nothing reliable and the GTK scale is kept.
pub(crate) fn x11_request_scale(
    root_size: (i32, i32),
    monitors_extent: (i32, i32),
    surface_scale: i32,
) -> f64 {
    let fallback = f64::from(surface_scale.max(1));
    let (root_w, root_h) = root_size;
    let (logical_w, logical_h) = monitors_extent;
    if root_w <= 0 || root_h <= 0 || logical_w <= 0 || logical_h <= 0 {
        return fallback;
    }
    let ratio_w = f64::from(root_w) / f64::from(logical_w);
    let ratio_h = f64::from(root_h) / f64::from(logical_h);
    if (ratio_w - ratio_h).abs() > 0.02 * ratio_w.max(ratio_h) {
        return fallback;
    }
    let ratio = (ratio_w + ratio_h) / 2.0;
    if !(1.0..=4.0).contains(&(ratio + 0.01)) || (ratio - fallback).abs() < 0.02 {
        return fallback;
    }
    ratio
}

/// Convert an application-pixel length to the X11 pixels a request must carry.
pub(crate) fn to_x11_pixels(value: i32, scale: f64) -> i32 {
    (f64::from(value) * scale).round() as i32
}

/// Convert an X11-pixel length back to application pixels.
pub(crate) fn from_x11_pixels(value: i32, scale: f64) -> i32 {
    (f64::from(value) / scale).round() as i32
}

/// The far corner of every monitor GDK reports, in application pixels.
fn gdk_monitors_extent(display: &gdk::Display) -> (i32, i32) {
    let monitors = display.monitors();
    let mut extent = (0, 0);
    for index in 0..monitors.n_items() {
        let Some(monitor) = monitors
            .item(index)
            .and_then(|item| item.downcast::<gdk::Monitor>().ok())
        else {
            continue;
        };
        let geometry = monitor.geometry();
        extent.0 = extent.0.max(geometry.x() + geometry.width());
        extent.1 = extent.1.max(geometry.y() + geometry.height());
    }
    extent
}

/// The scale an X11 request on `surface` has to use; see [`x11_request_scale`].
///
/// # Safety
/// `xdisplay` must be the live Xlib display behind `display`.
unsafe fn x11_surface_request_scale(
    display: &gdk::Display,
    xdisplay: *mut XDisplay,
    surface: &gdk::Surface,
) -> f64 {
    let screen = unsafe { XDefaultScreen(xdisplay) };
    let root = unsafe {
        (
            XDisplayWidth(xdisplay, screen),
            XDisplayHeight(xdisplay, screen),
        )
    };
    x11_request_scale(root, gdk_monitors_extent(display), surface.scale_factor())
}

/// Resize a mapped player toplevel where X11 permits a direct request. Wayland
/// uses the matching `GtkWindow::set_default_size` request made by the caller.
pub(crate) fn resize_player_window_on_x11(
    window: &gtk::ApplicationWindow,
    size: window_fit::WindowSize,
) -> bool {
    use gtk::glib::translate::ToGlibPtr;

    let Some(display) = gdk::Display::default() else {
        return false;
    };
    if display.type_().name() != "GdkX11Display" {
        return false;
    }
    let Some(surface) = window.surface() else {
        return false;
    };
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return false;
        }
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        if xid == 0 {
            return false;
        }
        let scale = x11_surface_request_scale(&display, xdisplay, &surface);
        let resized = XResizeWindow(
            xdisplay,
            xid,
            to_x11_pixels(size.width, scale).max(1) as libc::c_uint,
            to_x11_pixels(size.height, scale).max(1) as libc::c_uint,
        );
        XFlush(xdisplay);
        resized != 0
    }
}

pub(crate) fn current_player_position_on_x11(
    window: &gtk::ApplicationWindow,
) -> Option<window_fit::WindowPoint> {
    use gtk::glib::translate::ToGlibPtr;

    let display = gdk::Display::default()?;
    if display.type_().name() != "GdkX11Display" {
        return None;
    }
    let surface = window.surface()?;
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return None;
        }
        let scale = x11_surface_request_scale(&display, xdisplay, &surface);
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let root = XDefaultRootWindow(xdisplay);
        let mut x = 0;
        let mut y = 0;
        let mut child = 0;
        (xid != 0
            && XTranslateCoordinates(xdisplay, xid, root, 0, 0, &mut x, &mut y, &mut child) != 0)
            .then_some(window_fit::WindowPoint {
                x: from_x11_pixels(x, scale),
                y: from_x11_pixels(y, scale),
            })
    }
}

pub(crate) fn current_pointer_position_on_x11(
    window: &gtk::ApplicationWindow,
) -> Option<window_fit::WindowPoint> {
    use gtk::glib::translate::ToGlibPtr;

    let display = gdk::Display::default()?;
    if display.type_().name() != "GdkX11Display" {
        return None;
    }
    let surface = window.surface()?;
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return None;
        }
        let scale = x11_surface_request_scale(&display, xdisplay, &surface);
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let mut root = 0;
        let mut child = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;
        (xid != 0
            && XQueryPointer(
                xdisplay,
                xid,
                &mut root,
                &mut child,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            ) != 0)
            .then_some(window_fit::WindowPoint {
                x: from_x11_pixels(root_x, scale),
                y: from_x11_pixels(root_y, scale),
            })
    }
}

pub(crate) fn primary_pointer_down_on_x11(window: &gtk::ApplicationWindow) -> Option<bool> {
    use gtk::glib::translate::ToGlibPtr;

    let display = gdk::Display::default()?;
    if display.type_().name() != "GdkX11Display" {
        return None;
    }
    let surface = window.surface()?;
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return None;
        }
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let mut root = 0;
        let mut child = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;
        (xid != 0
            && XQueryPointer(
                xdisplay,
                xid,
                &mut root,
                &mut child,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            ) != 0)
            .then_some(mask & (1 << 8) != 0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AlwaysOnTopBackend {
    X11Ewmh,
    WaylandMenu,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AlwaysOnTopResult {
    Applied,
    Unavailable,
}

pub(crate) const WAYLAND_PIN_HINT: &str = "Alt+Space → Always on Top";

pub(crate) fn always_on_top_backend(display_type_name: &str) -> AlwaysOnTopBackend {
    match display_type_name {
        "GdkX11Display" => AlwaysOnTopBackend::X11Ewmh,
        "GdkWaylandDisplay" => AlwaysOnTopBackend::WaylandMenu,
        _ => AlwaysOnTopBackend::Unavailable,
    }
}

fn connect_window_pin(
    pin: &gtk::Button,
    window: &gtk::ApplicationWindow,
    pinned: Rc<Cell<bool>>,
    toast: Rc<StatusToast>,
) {
    let display = gtk::prelude::WidgetExt::display(window);
    if always_on_top_backend(display.type_().name()) == AlwaysOnTopBackend::WaylandMenu {
        // Mutter owns both the Above setting and its checkmark. Send the
        // original input serial while the pointer or touch grab is valid.
        pin.set_tooltip_text(Some("Choose Always on Top in the window menu"));
        let press = gtk::GestureClick::new();
        press.set_button(gdk::BUTTON_PRIMARY);
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        press.connect_pressed(|gesture, _, _, _| {
            let Some(event) = gesture.current_event() else {
                return;
            };
            let Some(toplevel) = event.surface().and_downcast::<gdk::Toplevel>() else {
                return;
            };
            if toplevel.show_window_menu(&event) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("interaction: always-on-top=window-menu");
                }
            }
        });
        pin.add_controller(press);
        // Keyboard and accessibility activations have no pointer serial.
        pin.connect_clicked(move |_| {
            toast.show(WAYLAND_PIN_HINT);
        });
        return;
    }

    pin.set_tooltip_text(Some("Always on top"));
    let window = window.downgrade();
    pin.connect_clicked(move |button| {
        let Some(window) = window.upgrade() else {
            return;
        };
        let enabled = !pinned.get();
        let result = set_window_always_on_top(&window, enabled);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: always-on-top={} requested={}",
                match result {
                    AlwaysOnTopResult::Applied => "applied",
                    AlwaysOnTopResult::Unavailable => "unavailable",
                },
                u8::from(enabled)
            );
        }
        match result {
            AlwaysOnTopResult::Applied => {
                pinned.set(enabled);
                if enabled {
                    button.add_css_class("is-selected");
                    button.set_tooltip_text(Some("Disable always on top"));
                } else {
                    button.remove_css_class("is-selected");
                    button.set_tooltip_text(Some("Always on top"));
                }
            }
            AlwaysOnTopResult::Unavailable => {
                toast.show("Always on top is unavailable on this desktop");
            }
        }
    });
}

/// Center the fitted window where X11 permits explicit toplevel positioning.
/// Wayland intentionally exposes no client-controlled global coordinates, so
/// Mutter remains responsible for keeping the already-bounded surface visible.
pub(crate) fn move_resize_player_window_on_x11(
    window: &impl IsA<gtk::Window>,
    position: window_fit::WindowPoint,
    size: window_fit::WindowSize,
) -> bool {
    use gtk::glib::translate::ToGlibPtr;

    let window = window.upcast_ref::<gtk::Window>();
    let Some(display) = gdk::Display::default() else {
        return false;
    };
    if display.type_().name() != "GdkX11Display" {
        return false;
    }
    let Some(surface) = window.surface() else {
        return false;
    };
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return false;
        }
        // Position and size both travel in X11 pixels; see `x11_request_scale` (#719).
        let scale = x11_surface_request_scale(&display, xdisplay, &surface);
        let x = to_x11_pixels(position.x, scale);
        let y = to_x11_pixels(position.y, scale);
        let width = to_x11_pixels(size.width, scale).max(1);
        let height = to_x11_pixels(size.height, scale).max(1);
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        if xid == 0 {
            return false;
        }
        let move_resize = XInternAtom(xdisplay, c"_NET_MOVERESIZE_WINDOW".as_ptr(), 0);
        let moved = if move_resize != 0 {
            let client_message = XClientMessageEvent {
                type_: 33,
                serial: 0,
                send_event: 1,
                display: xdisplay,
                window: xid,
                message_type: move_resize,
                format: 32,
                // EWMH: x/y/width/height are present (bits 8-11), source is a
                // normal application (1 in bits 12-15).
                data: XClientMessageData {
                    longs: [
                        (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11) | (1 << 12),
                        libc::c_long::from(x),
                        libc::c_long::from(y),
                        libc::c_long::from(width),
                        libc::c_long::from(height),
                    ],
                },
            };
            let mut event = XEvent { client_message };
            let root = XDefaultRootWindow(xdisplay);
            let mask = (1 << 20) | (1 << 19);
            XSendEvent(xdisplay, root, 0, mask, &mut event)
        } else {
            XMoveResizeWindow(
                xdisplay,
                xid,
                x,
                y,
                width as libc::c_uint,
                height as libc::c_uint,
            )
        };
        XFlush(xdisplay);
        moved != 0
    }
}

/// Ask an EWMH X11 window manager to add/remove `_NET_WM_STATE_ABOVE`.
/// Wayland returns [`AlwaysOnTopResult::Unavailable`]: GTK exposes no portable
/// protocol for clients to force this state, and modal/transient flags are not
/// substitutes.
pub(crate) fn set_window_always_on_top(
    window: &gtk::ApplicationWindow,
    enabled: bool,
) -> AlwaysOnTopResult {
    use gtk::glib::translate::ToGlibPtr;

    let Some(surface) = window.surface() else {
        return AlwaysOnTopResult::Unavailable;
    };
    let display = surface.display();
    if always_on_top_backend(display.type_().name()) != AlwaysOnTopBackend::X11Ewmh {
        return AlwaysOnTopResult::Unavailable;
    }

    let state_name = c"_NET_WM_STATE";
    let above_name = c"_NET_WM_STATE_ABOVE";
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return AlwaysOnTopResult::Unavailable;
        }
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let message_type = XInternAtom(xdisplay, state_name.as_ptr(), 0);
        let above = XInternAtom(xdisplay, above_name.as_ptr(), 0);
        if xid == 0 || message_type == 0 || above == 0 {
            return AlwaysOnTopResult::Unavailable;
        }

        let client_message = XClientMessageEvent {
            type_: 33,
            serial: 0,
            send_event: 1,
            display: xdisplay,
            window: xid,
            message_type,
            format: 32,
            data: XClientMessageData {
                longs: [if enabled { 1 } else { 0 }, above as libc::c_long, 0, 1, 0],
            },
        };
        let mut event = XEvent { client_message };
        let root = XDefaultRootWindow(xdisplay);
        let mask = (1 << 20) | (1 << 19);
        let sent = XSendEvent(xdisplay, root, 0, mask, &mut event);
        XFlush(xdisplay);
        if sent != 0 {
            AlwaysOnTopResult::Applied
        } else {
            AlwaysOnTopResult::Unavailable
        }
    }
}

/// Re-assert a fullscreen state change with an EWMH `_NET_WM_STATE` client
/// message where X11 permits one.
///
/// `GtkWindow::fullscreen` records the state on the GDK toplevel and sends the
/// request once; a window manager that loses that message while reconfiguring
/// the same toplevel (the compact-restore resize races the fullscreen request)
/// never sees it again, because GTK believes the state is already requested.
/// This explicit message is the recovery path the acknowledgement-timeout
/// retry drives. Returns `false` where no X11 channel exists — on Wayland the
/// compositor owns the state and GTK's own request is the only channel.
pub(crate) fn reassert_window_fullscreen_on_x11(
    window: &gtk::ApplicationWindow,
    fullscreen: bool,
) -> bool {
    use gtk::glib::translate::ToGlibPtr;

    let Some(display) = gdk::Display::default() else {
        return false;
    };
    if display.type_().name() != "GdkX11Display" {
        return false;
    }
    let Some(surface) = window.surface() else {
        return false;
    };

    let state_name = c"_NET_WM_STATE";
    let fullscreen_name = c"_NET_WM_STATE_FULLSCREEN";
    unsafe {
        let xdisplay = gdk_x11_display_get_xdisplay(display.to_glib_none().0);
        if xdisplay.is_null() {
            return false;
        }
        let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let message_type = XInternAtom(xdisplay, state_name.as_ptr(), 0);
        let fullscreen_atom = XInternAtom(xdisplay, fullscreen_name.as_ptr(), 0);
        if xid == 0 || message_type == 0 || fullscreen_atom == 0 {
            return false;
        }

        let client_message = XClientMessageEvent {
            type_: 33,
            serial: 0,
            send_event: 1,
            display: xdisplay,
            window: xid,
            message_type,
            format: 32,
            data: XClientMessageData {
                longs: [
                    if fullscreen { 1 } else { 0 },
                    fullscreen_atom as libc::c_long,
                    0,
                    1,
                    0,
                ],
            },
        };
        let mut event = XEvent { client_message };
        let root = XDefaultRootWindow(xdisplay);
        let mask = (1 << 20) | (1 << 19);
        let sent = XSendEvent(xdisplay, root, 0, mask, &mut event);
        XFlush(xdisplay);
        sent != 0
    }
}

pub(crate) fn player_window_control(kind: WindowControlKind, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-player-window-control");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(tooltip));
    button.set_child(Some(&window_control_icon(
        kind,
        "okp-player-window-control-glyph",
    )));
    button
}

pub(crate) fn sync_player_maximize_icon(button: &gtk::Button, window: &gtk::ApplicationWindow) {
    if window.is_maximized() {
        set_settings_window_control_kind(button, WindowControlKind::Restore);
        button.set_tooltip_text(Some("Restore"));
    } else {
        set_settings_window_control_kind(button, WindowControlKind::Maximize);
        button.set_tooltip_text(Some("Maximize"));
    }
}

/// Whether a press at `(x, y)` in `root` lands on something the user clicks rather than drags:
/// a button, menu button, entry, dropdown, switch or slider. A missing pick counts as
/// interactive so a press that cannot be classified is never turned into a window move.
pub(crate) fn window_drag_point_is_interactive(root: &gtk::Widget, x: f64, y: f64) -> bool {
    let Some(target) = root.pick(x, y, gtk::PickFlags::DEFAULT) else {
        return true;
    };
    let mut current = Some(target);
    while let Some(widget) = current {
        if widget.is::<gtk::Button>()
            || widget.is::<gtk::MenuButton>()
            || widget.is::<gtk::ToggleButton>()
            || widget.is::<gtk::CheckButton>()
            || widget.is::<gtk::Entry>()
            || widget.is::<gtk::SearchEntry>()
            || widget.is::<gtk::PasswordEntry>()
            || widget.is::<gtk::Text>()
            || widget.is::<gtk::DropDown>()
            || widget.is::<gtk::Switch>()
            || widget.is::<gtk::Scale>()
            || widget.is::<gtk::Scrollbar>()
            || widget.is::<gtk::ScrolledWindow>()
            || widget.is::<gtk::Paned>()
            || widget.is::<gtk::ListBoxRow>()
            || widget.is::<gtk::SpinButton>()
            || widget.is::<gtk::Popover>()
        {
            return true;
        }
        if widget == *root {
            return false;
        }
        current = widget.parent();
    }
    false
}

/// Make the empty parts of a title bar move the window, the way a native titlebar does.
///
/// A bare press never moves the window: the move starts only once the pointer has travelled
/// `video_click::WINDOW_MOVE_THRESHOLD` pixels from a press that did not land on a control.
/// Starting `begin_move` on the press itself makes Wayland compositors (Hyprland) take the
/// pointer grab at once, which jolts the window and swallows the click on any button under
/// it. A double click on empty bar space toggles maximize, never over a control.
pub(crate) fn connect_player_window_drag(
    widget: &impl IsA<gtk::Widget>,
    window: &gtk::ApplicationWindow,
) {
    let root: gtk::Widget = widget.as_ref().clone();
    // Mark the whole strip, including its children, for the canvas gesture.
    root.add_css_class("okp-native-drag-owner");

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let over_interactive = Rc::new(Cell::new(true));
    let moving = Rc::new(Cell::new(false));
    {
        let root = root.clone();
        let over_interactive = Rc::clone(&over_interactive);
        let moving = Rc::clone(&moving);
        drag.connect_drag_begin(move |_, x, y| {
            over_interactive.set(window_drag_point_is_interactive(&root, x, y));
            moving.set(false);
        });
    }
    {
        let window = window.clone();
        let over_interactive = Rc::clone(&over_interactive);
        let moving = Rc::clone(&moving);
        drag.connect_drag_update(move |gesture, offset_x, offset_y| {
            let context = video_click::WindowDragContext {
                fullscreen: window.is_fullscreen(),
                maximized: window.is_maximized(),
                over_interactive: over_interactive.get(),
                already_moving: moving.get(),
            };
            if video_click::window_drag_action(context, offset_x, offset_y)
                != video_click::WindowDragAction::BeginMove
            {
                return;
            }
            moving.set(true);
            if !begin_native_window_move_from_drag(gesture, &window) {
                moving.set(false);
                over_interactive.set(true);
            }
        });
    }
    {
        let moving = Rc::clone(&moving);
        drag.connect_drag_end(move |_, _, _| moving.set(false));
    }
    {
        let moving = Rc::clone(&moving);
        drag.connect_cancel(move |_, _| moving.set(false));
    }
    root.add_controller(drag);

    let double_click = gtk::GestureClick::new();
    double_click.set_button(gdk::BUTTON_PRIMARY);
    let maximize_window = window.clone();
    let click_root = root.clone();
    double_click.connect_pressed(move |_, n_press, x, y| {
        if n_press != 2 || window_drag_point_is_interactive(&click_root, x, y) {
            return;
        }
        if maximize_window.is_maximized() {
            maximize_window.unmaximize();
        } else {
            maximize_window.maximize();
        }
    });
    root.add_controller(double_click);
}

/// Hand a thresholded pointer drag to the window manager using GTK's own
/// press-coordinate contract. `GdkToplevel::begin_move` requires the surface
/// coordinate of the press that began the drag, not the pointer's later
/// threshold-crossing position. Keep the controller live after the handoff:
/// resetting it, synchronously or from an idle callback, cancels the sequence
/// while Mutter owns the interactive move. End/cancel edges clear normal state,
/// and each fresh drag begin recovers if a compositor consumed those edges.
///
/// Wayland needs one concession on top of that contract: GDK ignores the
/// coordinates there and consumes the seat's current implicit-grab serial inside
/// `begin_move`, so GTK must not claim the sequence around the handoff either —
/// doing so invalidates the compositor-owned grab and unmaps the player
/// mid-drag. X11 keeps the GtkWindowHandle-style claim; the shared click
/// suppressor prevents release leakage on either backend.
pub(crate) fn begin_native_window_move_from_drag(
    gesture: &gtk::GestureDrag,
    window: &gtk::ApplicationWindow,
) -> bool {
    let Some(device) = gesture.current_event_device() else {
        return false;
    };
    let button = gesture.current_button() as i32;
    let timestamp = gesture.current_event_time();
    let Some(surface) = window.surface() else {
        return false;
    };
    let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() else {
        return false;
    };

    let display = gtk::prelude::WidgetExt::display(window);
    let wayland = is_wayland_display(display.type_().name());
    if wayland {
        // GDK's Wayland implementation ignores the coordinates and uses the
        // seat's last implicit-grab serial to issue xdg_toplevel.move. Changing
        // the GTK sequence state around this call can invalidate or terminate
        // that compositor-owned grab, matching the live player unmap during a
        // non-OSC drag.
        toplevel.begin_move(&device, button, 0.0, 0.0, timestamp);
        return true;
    }

    let Some((widget_x, widget_y)) = gesture.start_point() else {
        return false;
    };
    let Some(drag_widget) = gesture.widget() else {
        return false;
    };
    let widget_point = gtk::graphene::Point::new(widget_x as f32, widget_y as f32);
    let Some(window_point) = drag_widget.compute_point(window, &widget_point) else {
        return false;
    };
    let (surface_x, surface_y) = window.surface_transform();

    gesture.set_state(gtk::EventSequenceState::Claimed);
    toplevel.begin_move(
        &device,
        button,
        f64::from(window_point.x()) + surface_x,
        f64::from(window_point.y()) + surface_y,
        timestamp,
    );
    true
}

/// Smallest client the interactive resize will settle on, keeping the OSC
/// transport usable on either orientation. The core clamp grows the derived axis
/// as needed to keep both dimensions above this floor while holding the aspect.
const MIN_RESIZE_CLIENT: window_fit::WindowSize = window_fit::WindowSize {
    width: 320,
    height: 180,
};

/// Shared live state for the Shift-locked interactive resize (issue #331).
///
/// One drag session at a time is created by a resize handle and resolved from
/// its pointer updates; `shift_held` is tracked by a window-level modifier
/// controller so pressing or releasing either Shift key mid-drag is
/// deterministic. All geometry/state decisions live in `okp_core::aspect_resize`;
/// this only shuttles observations in and applies the answer.
#[derive(Clone)]
pub(crate) struct AspectResizeState {
    session: Rc<RefCell<Option<aspect_resize::AspectResize>>>,
    shift_held: Rc<Cell<bool>>,
    work_area: Rc<Cell<Option<window_fit::WindowRect>>>,
    start_position_x11: Rc<Cell<Option<window_fit::WindowPoint>>>,
    last_requested: Rc<Cell<Option<window_fit::WindowSize>>>,
    /// Which side owns the toplevel size on Wayland, and whether the app pins it (#1166).
    authority: Rc<Cell<resize_authority::ResizeAuthority>>,
    /// Last laid-out size and whether it was maximized/fullscreen, to tell compositor-made
    /// size changes from the app's own requests.
    last_layout: Rc<Cell<Option<(window_fit::WindowSize, bool)>>>,
}

impl AspectResizeState {
    pub(crate) fn new() -> Self {
        Self {
            session: Rc::new(RefCell::new(None)),
            shift_held: Rc::new(Cell::new(false)),
            work_area: Rc::new(Cell::new(None)),
            start_position_x11: Rc::new(Cell::new(None)),
            last_requested: Rc::new(Cell::new(None)),
            authority: Rc::new(Cell::new(resize_authority::ResizeAuthority::new())),
            last_layout: Rc::new(Cell::new(None)),
        }
    }

    fn update_authority<R>(
        &self,
        change: impl FnOnce(&mut resize_authority::ResizeAuthority) -> R,
    ) -> R {
        let mut authority = self.authority.get();
        let result = change(&mut authority);
        self.authority.set(authority);
        result
    }
}

/// Pin the toplevel at its current size: a non-resizable GDK toplevel advertises
/// `min == max == default size`, and GDK constrains even a stale `resizing` configure by those
/// hints, so each later `set_default_size` takes effect. See `okp_core::resize_authority`.
fn pin_window_size(window: &gtk::ApplicationWindow) {
    if window.is_resizable() {
        let size = current_client_size(window);
        window.set_default_size(size.width, size.height);
        window.set_resizable(false);
    }
}

fn apply_pin_action(window: &gtk::ApplicationWindow, action: resize_authority::PinAction) {
    if action == resize_authority::PinAction::Release {
        window.set_resizable(true);
        if env::var_os("OKP_DEBUG_WINDOW_RESIZE").is_some() {
            eprintln!(
                "resize pin released at {}x{}",
                window.width(),
                window.height()
            );
        }
    }
}

/// End the app's part of an interactive resize and release the pin when that is safe.
fn finish_aspect_resize(window: &gtk::ApplicationWindow, state: &AspectResizeState) {
    clear_aspect_resize_session(state);
    let action = state.update_authority(|authority| authority.end_drag());
    apply_pin_action(window, action);
}

/// Feed toplevel observations into the resize authority: any state change arrives in a fresh
/// configure, and a size change the app did not request came from the compositor.
pub(crate) fn connect_resize_authority(window: &gtk::ApplicationWindow, state: &AspectResizeState) {
    let realize_state = state.clone();
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else {
            return;
        };
        if !is_wayland_display(surface.display().type_().name()) {
            return;
        }
        let Ok(toplevel) = surface.clone().downcast::<gdk::Toplevel>() else {
            return;
        };
        let state_window = window.downgrade();
        let state_resize = realize_state.clone();
        toplevel.connect_state_notify(move |_| {
            let Some(window) = state_window.upgrade() else {
                return;
            };
            let action = state_resize.update_authority(|authority| authority.configure_refreshed());
            apply_pin_action(&window, action);
        });
        let layout_window = window.downgrade();
        let layout_state = realize_state.clone();
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let motion_state = realize_state.clone();
        motion.connect_motion(move |_, _, _| {
            motion_state.update_authority(|authority| authority.pointer_seen());
        });
        let enter_state = realize_state.clone();
        motion.connect_enter(move |_, _, _| {
            enter_state.update_authority(|authority| authority.pointer_seen());
        });
        window.add_controller(motion);
        // Compare the window's own size: the surface size can include CSD shadow margins.
        surface.connect_layout(move |_, _, _| {
            let Some(window) = layout_window.upgrade() else {
                return;
            };
            let size = current_client_size(&window);
            let (width, height) = (size.width, size.height);
            let fixed_state = window.is_maximized() || window.is_fullscreen();
            let previous = layout_state.last_layout.replace(Some((size, fixed_state)));
            let Some((previous_size, previous_fixed)) = previous else {
                return;
            };
            let requested = layout_state.last_requested.get() == Some(size)
                || window.default_size() == (width, height);
            if previous_size != size && !fixed_state && !previous_fixed && !requested {
                layout_state.update_authority(|authority| authority.compositor_resized());
            }
        });
    });
}

fn current_client_size(window: &gtk::ApplicationWindow) -> window_fit::WindowSize {
    window_fit::WindowSize {
        width: window.width().max(1),
        height: window.height().max(1),
    }
}

/// GTK reports the compositor's logical toplevel bounds through `compute-size`;
/// on GNOME those bounds are the usable workarea rather than the full monitor.
/// Fall back to monitor geometry only before the first bounds report arrives.
fn current_resize_work_area(
    window: &gtk::ApplicationWindow,
    state: &AspectResizeState,
) -> window_fit::WindowRect {
    state.work_area.get().unwrap_or_else(|| {
        window
            .surface()
            .and_then(|surface| surface.display().monitor_at_surface(&surface))
            .map(|monitor| monitor.geometry())
            .filter(|geometry| geometry.width() > 0 && geometry.height() > 0)
            .map(|geometry| window_fit::WindowRect {
                x: geometry.x(),
                y: geometry.y(),
                width: geometry.width(),
                height: geometry.height(),
            })
            .unwrap_or(window_fit::WindowRect {
                x: 0,
                y: 0,
                width: i32::MAX,
                height: i32::MAX,
            })
    })
}

fn aspect_resize_edge(edge: gdk::SurfaceEdge) -> aspect_resize::ResizeEdge {
    match edge {
        gdk::SurfaceEdge::North => aspect_resize::ResizeEdge::Top,
        gdk::SurfaceEdge::South => aspect_resize::ResizeEdge::Bottom,
        gdk::SurfaceEdge::West => aspect_resize::ResizeEdge::Left,
        gdk::SurfaceEdge::East => aspect_resize::ResizeEdge::Right,
        gdk::SurfaceEdge::NorthWest => aspect_resize::ResizeEdge::TopLeft,
        gdk::SurfaceEdge::NorthEast => aspect_resize::ResizeEdge::TopRight,
        gdk::SurfaceEdge::SouthWest => aspect_resize::ResizeEdge::BottomLeft,
        // SurfaceEdge is non-exhaustive; SouthEast and any future variant fall
        // through to the bottom-right grip, the safest default anchor.
        _ => aspect_resize::ResizeEdge::BottomRight,
    }
}

/// Track the aggregate modifier mask so left and right Shift remain independent:
/// releasing one key while the other is held leaves the lock active. On X11
/// and for Shift-initiated Wayland drags, modifier and pointer updates share
/// one app-owned session.
pub(crate) fn connect_aspect_resize_shift(
    window: &gtk::ApplicationWindow,
    state: &AspectResizeState,
) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let modifiers_state = state.clone();
    keys.connect_modifiers(move |_, modifiers| {
        apply_shift(
            &modifiers_state,
            modifiers.contains(gdk::ModifierType::SHIFT_MASK),
        );
        glib::Propagation::Proceed
    });
    window.add_controller(keys);

    // GestureDrag normally ends the session. Keep a raw release failsafe for a
    // compositor/window-state interruption so stale geometry cannot affect a
    // later drag.
    let legacy = gtk::EventControllerLegacy::new();
    legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
    let end_state = state.clone();
    let end_window = window.downgrade();
    legacy.connect_event(move |_, event| {
        if event.event_type() == gdk::EventType::ButtonRelease
            && let Some(window) = end_window.upgrade()
        {
            finish_aspect_resize(&window, &end_state);
        }
        glib::Propagation::Proceed
    });
    window.add_controller(legacy);

    // Entering maximize or fullscreen supersedes any interactive resize; drop a
    // lingering session so its lock cannot reshape the maximized/fullscreen size.
    let maximized_state = state.clone();
    window.connect_maximized_notify(move |_| clear_aspect_resize_session(&maximized_state));
    let fullscreen_state = state.clone();
    window.connect_notify_local(Some("fullscreened"), move |_, _| {
        clear_aspect_resize_session(&fullscreen_state)
    });
}

/// Abandon any in-flight aspect-lock session. Called when the window enters a
/// state that supersedes an interactive resize (maximize/fullscreen), so a
/// lingering lock can never distort a later drag.
pub(crate) fn clear_aspect_resize_session(state: &AspectResizeState) {
    state.session.borrow_mut().take();
    state.start_position_x11.set(None);
    state.last_requested.set(None);
}

fn apply_shift(state: &AspectResizeState, pressed: bool) {
    if state.shift_held.get() == pressed {
        return;
    }
    state.shift_held.set(pressed);
    if let Some(session) = state.session.borrow_mut().as_mut() {
        session.set_shift(pressed);
    }
}

/// Clip the picture, not the grip targets at the rounded corners.
pub(crate) fn install_resize_frame(
    window: &gtk::ApplicationWindow,
    content: &gtk::Overlay,
    grips: &[gtk::Box],
) {
    let layer = gtk::Overlay::new();
    window.set_overflow(gtk::Overflow::Visible);
    content.set_overflow(gtk::Overflow::Hidden);
    layer.set_child(Some(content));
    window_frame::add_outline(&layer);
    layer.add_overlay(&window_frame::always_drawn());
    for grip in grips {
        layer.add_overlay(grip);
    }
    // The handles must also stop intercepting clicks when the window fills
    // the screen. The outline is hidden by the corresponding CSS rules.
    for state in ["maximized", "fullscreened"] {
        let grips = grips.to_vec();
        window.connect_notify_local(Some(state), move |window, _| {
            for grip in &grips {
                grip.set_visible(!window.is_maximized() && !window.is_fullscreen());
            }
        });
    }
    window.set_child(Some(&layer));
}

// The corner is a full square except where its inner part would cover
// a real control. Ask the content below it, since buttons can move, disappear
// or switch sides with the desktop's window-control layout.
mod resize_grip {
    use super::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub(super) struct Grip;

    #[glib::object_subclass]
    impl ObjectSubclass for Grip {
        const NAME: &'static str = "OkpResizeGrip";
        type Type = super::ResizeGrip;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Grip {}
    impl BoxImpl for Grip {}

    impl WidgetImpl for Grip {
        fn contains(&self, x: f64, y: f64) -> bool {
            let grip = self.obj();
            let (w, h) = (f64::from(grip.width()), f64::from(grip.height()));
            if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
                return false;
            }
            // Use half-open bounds even where GTK would include the right
            // or bottom endpoint, shared with the next grip or the content.
            if grip.halign() == gtk::Align::Fill || grip.valign() == gtk::Align::Fill {
                return true;
            }
            let dx = if grip.halign() == gtk::Align::Start {
                x
            } else {
                w - x
            };
            let dy = if grip.valign() == gtk::Align::Start {
                y
            } else {
                h - y
            };
            if dx.min(dy) < 10.0 {
                return true;
            }
            let Some(root) = grip.parent().and_downcast::<gtk::Overlay>() else {
                return true;
            };
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            let Some(content) = root.child() else {
                return true;
            };
            let Some(p) = grip.compute_point(&content, &point) else {
                return true;
            };
            !content
                .pick(p.x().into(), p.y().into(), gtk::PickFlags::DEFAULT)
                .is_some_and(|target| player_context_menu_target_is_interactive(&root, &target))
        }
    }
}

glib::wrapper! {
    struct ResizeGrip(ObjectSubclass<resize_grip::Grip>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

pub(crate) fn build_player_resize_handles(
    window: &gtk::ApplicationWindow,
    aspect_resize_state: &AspectResizeState,
) -> Vec<gtk::Box> {
    use gtk::Align::{End, Fill, Start};
    let specs = [
        (
            gdk::SurfaceEdge::NorthWest,
            Start,
            Start,
            "nwse-resize",
            "nw",
        ),
        (gdk::SurfaceEdge::North, Fill, Start, "ns-resize", "n"),
        (gdk::SurfaceEdge::NorthEast, End, Start, "nesw-resize", "ne"),
        (gdk::SurfaceEdge::West, Start, Fill, "ew-resize", "w"),
        (gdk::SurfaceEdge::East, End, Fill, "ew-resize", "e"),
        (gdk::SurfaceEdge::SouthWest, Start, End, "nesw-resize", "sw"),
        (gdk::SurfaceEdge::South, Fill, End, "ns-resize", "s"),
        (gdk::SurfaceEdge::SouthEast, End, End, "nwse-resize", "se"),
    ];
    specs
        .into_iter()
        .map(|(edge, halign, valign, cursor, side)| {
            let handle: gtk::Box = glib::Object::new::<ResizeGrip>().upcast();
            handle.add_css_class("okp-resize-handle");
            handle.add_css_class(&format!("okp-resize-{side}"));
            handle.set_halign(halign);
            handle.set_valign(valign);
            handle.set_cursor_from_name(Some(cursor));
            connect_player_window_resize(&handle, window, edge, aspect_resize_state);
            handle
        })
        .collect()
}

/// The current pointer position in the stable drag-origin coordinate space.
/// On X11 this is the root-coordinate pointer position so opposite-edge/corner
/// anchoring can be computed; on Wayland it is the GDK surface-event position of
/// the active drag event, which stays in the same toplevel surface and is not
/// rebased by the resize handle's allocation.
fn current_drag_pointer(
    gesture: &gtk::GestureDrag,
    window: &gtk::ApplicationWindow,
) -> Option<aspect_resize::PointerDelta> {
    current_pointer_position_on_x11(window)
        .map(|p| aspect_resize::PointerDelta {
            x: f64::from(p.x),
            y: f64::from(p.y),
        })
        .or_else(|| current_event_surface_position(gesture))
}

fn current_event_surface_position(
    gesture: &gtk::GestureDrag,
) -> Option<aspect_resize::PointerDelta> {
    let event = gesture.current_event()?;
    let (x, y) = event.position()?;
    Some(aspect_resize::PointerDelta { x, y })
}

pub(crate) fn connect_player_window_resize(
    widget: &gtk::Box,
    window: &gtk::ApplicationWindow,
    edge: gdk::SurfaceEdge,
    aspect_resize_state: &AspectResizeState,
) {
    let gesture = gtk::GestureDrag::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    let resize_window = window.downgrade();
    let resize_state = aspect_resize_state.clone();
    gesture.connect_drag_begin(move |gesture, x, y| {
        let Some(resize_window) = resize_window.upgrade() else { return; };
        let debug_resize = env::var_os("OKP_DEBUG_WINDOW_RESIZE").is_some();
        if debug_resize {
            eprintln!("resize drag begin edge={edge:?} local=({x:.1},{y:.1})");
        }

        if resize_window.is_fullscreen() || resize_window.is_maximized() {
            if debug_resize {
                eprintln!("resize ignored: fullscreen/maximized");
            }
            return;
        }
        apply_shift(
            &resize_state,
            gesture
                .current_event_state()
                .contains(gdk::ModifierType::SHIFT_MASK),
        );
        // Only the compositor can move the top or left origin on Wayland, so ordinary
        // drags are handed to it while the seat's implicit grab is still valid.
        // Shift-initiated drags keep the app's aspect-locked geometry, and so does every
        // drag while the app pins the size after a compositor resize (#1166). Shift pressed
        // after the compositor took a drag never reaches the app: that drag stays unlocked.
        clear_aspect_resize_session(&resize_state);
        let wayland_toplevel = resize_window
            .surface()
            .filter(|surface| is_wayland_display(surface.display().type_().name()))
            .and_then(|surface| surface.downcast::<gdk::Toplevel>().ok());
        let compositor_input = gesture
            .current_event_device()
            .zip(current_event_surface_position(gesture));
        let route = resize_state.update_authority(|authority| {
            authority.begin_drag(
                resize_state.shift_held.get(),
                wayland_toplevel.is_some() && compositor_input.is_some(),
            )
        });
        if debug_resize {
            eprintln!("resize route edge={edge:?} {route:?}");
        }
        match route {
            resize_authority::DragRoute::Compositor => {
                if let (Some(toplevel), Some((device, point))) = (wayland_toplevel, compositor_input) {
                    toplevel.begin_resize(
                        edge, Some(&device), gesture.current_button() as i32,
                        point.x, point.y, gesture.current_event_time(),
                    );
                }
                return;
            }
            resize_authority::DragRoute::Client { pin: true } => pin_window_size(&resize_window),
            resize_authority::DragRoute::Client { pin: false } => {}
        }
        let start_size = current_client_size(&resize_window);
        let start_position = current_player_position_on_x11(&resize_window);
        let max = aspect_resize::client_max_for_anchor(
            aspect_resize_edge(edge),
            start_size,
            start_position,
            current_resize_work_area(&resize_window, &resize_state),
        );
        let Some(start_pointer) = current_drag_pointer(gesture, &resize_window) else {
            if debug_resize {
                eprintln!("resize drag begin edge={edge:?}: no stable pointer origin, aborting");
            }
            finish_aspect_resize(&resize_window, &resize_state);
            return;
        };
        resize_state
            .session
            .replace(Some(aspect_resize::AspectResize::begin(
                aspect_resize_edge(edge),
                start_size,
                MIN_RESIZE_CLIENT,
                max,
                resize_state.shift_held.get(),
                start_pointer,
            )));
        resize_state.start_position_x11.set(start_position);
        resize_state.last_requested.set(Some(start_size));
        gesture.set_state(gtk::EventSequenceState::Claimed);
        if debug_resize {
            eprintln!(
                "resize session begin edge={edge:?} locked={} start={}x{} max={}x{} x11_anchor={} pointer=({:.1},{:.1})",
                resize_state.shift_held.get(),
                start_size.width,
                start_size.height,
                max.width,
                max.height,
                start_position.is_some(),
                start_pointer.x,
                start_pointer.y
            );
        }
    });

    let update_window = window.downgrade();
    let update_state = aspect_resize_state.clone();
    gesture.connect_drag_update(move |gesture, _offset_x, _offset_y| {
        let Some(update_window) = update_window.upgrade() else { return; };
        apply_shift(
            &update_state,
            gesture
                .current_event_state()
                .contains(gdk::ModifierType::SHIFT_MASK),
        );
        let Some(pointer) = current_drag_pointer(gesture, &update_window) else {
            return;
        };
        let Some(resolved) = update_state
            .session
            .borrow_mut()
            .as_mut()
            .map(|session| session.resolve(pointer))
        else {
            return;
        };
        if update_state.last_requested.get() == Some(resolved.size) {
            return;
        }
        update_state.last_requested.set(Some(resolved.size));

        update_window.set_default_size(resolved.size.width, resolved.size.height);
        if let Some(start) = update_state.start_position_x11.get() {
            move_resize_player_window_on_x11(
                &update_window,
                window_fit::WindowPoint {
                    x: start.x.saturating_add(resolved.position_delta.x),
                    y: start.y.saturating_add(resolved.position_delta.y),
                },
                resolved.size,
            );
        }
        if env::var_os("OKP_DEBUG_WINDOW_RESIZE").is_some() {
            eprintln!(
                "resize update edge={edge:?} shift={} pointer=({:.1},{:.1}) size={}x{} anchor=({}, {})",
                update_state.shift_held.get(),
                pointer.x,
                pointer.y,
                resolved.size.width,
                resolved.size.height,
                resolved.position_delta.x,
                resolved.position_delta.y
            );
        }
    });

    let end_state = aspect_resize_state.clone();
    let end_window = window.downgrade();
    gesture.connect_drag_end(move |_, _, _| {
        if let Some(window) = end_window.upgrade() {
            finish_aspect_resize(&window, &end_state);
        }
    });
    widget.add_controller(gesture);
}

/// A page switch is complete, fade included, within 300 ms of the click: the fade may take
/// only a small part of that, the rest belongs to building and drawing the page.
const PAGE_FADE_MS: u32 = 90;
/// The other pages are built once the start of the player is over.
const PREPARE_PAGES_AFTER: Duration = Duration::from_millis(1200);

pub(crate) fn build_empty_surface(
    window: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> EmptySurface {
    let facts = crate::disk_facts::DiskFacts::new();
    crate::history_view::ask_disk_ahead(&facts, &state.borrow());
    let initial_dark = resolve_live_appearance(&state.borrow().settings).is_dark();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("okp-idle-canvas");
    root.add_css_class(if initial_dark { "is-dark" } else { "is-light" });
    if idle_theme_is_high_contrast() {
        root.add_css_class("is-high-contrast");
    }

    let top_bar = Rc::new(crate::top_bar::TopBar::new(window));
    // Empty bar space moves the window past a small threshold; its buttons never do.
    connect_player_window_drag(&top_bar.bar, window);
    top_bar.bar.set_halign(gtk::Align::Fill);
    top_bar.bar.set_valign(gtk::Align::Start);

    let stack = gtk::Stack::new();
    stack.add_css_class("okp-idle-stack");
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    let animations_enabled = playback_animations_enabled();
    stack.set_transition_type(if animations_enabled {
        gtk::StackTransitionType::Crossfade
    } else {
        gtk::StackTransitionType::None
    });
    stack.set_transition_duration(if animations_enabled { PAGE_FADE_MS } else { 0 });

    let welcome_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    welcome_host.set_hexpand(true);
    welcome_host.set_vexpand(true);
    let history_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    history_host.set_hexpand(true);
    history_host.set_vexpand(true);
    stack.add_named(&welcome_host, Some("welcome"));
    stack.add_named(&history_host, Some("history"));
    let music = crate::music_view::MusicSurface::new(window, Rc::clone(&state));
    stack.add_named(&music.music_page, Some("music"));
    stack.add_named(&music.now_page, Some("now"));
    let library = crate::jellyfin_view::LibrarySurface::new(Rc::clone(&state));
    library.set_status_toast(Rc::clone(&status_toast));
    state.borrow_mut().library = Rc::downgrade(&library);
    stack.add_named(&library.page, Some("library"));
    let youtube = youtube_view::YoutubeView::new(window, &state, Rc::clone(&status_toast));
    state.borrow_mut().youtube = Rc::downgrade(&youtube);
    stack.add_named(&youtube.page, Some("youtube"));
    stack.set_visible_child_name("welcome");

    // Overlay top_bar above the stack so Home's lead bleeds to y = 0 behind it while
    // subpages sit cleanly underneath with a hairline on scroll.
    let content_overlay = gtk::Overlay::new();
    content_overlay.set_hexpand(true);
    content_overlay.set_vexpand(true);
    content_overlay.set_child(Some(&stack));
    content_overlay.add_overlay(&top_bar.bar);
    content_overlay.set_measure_overlay(&top_bar.bar, false);
    let results_shell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    results_shell.set_halign(gtk::Align::End);
    results_shell.set_valign(gtk::Align::Start);
    results_shell.set_vexpand(false);
    results_shell.set_margin_top(okp_core::shell_layout::TOP_BAR_HEIGHT + 4);
    results_shell.set_margin_end(12);
    results_shell.append(&top_bar.command.results);
    top_bar
        .command
        .results
        .bind_property("visible", &results_shell, "visible")
        .sync_create()
        .build();
    content_overlay.add_overlay(&results_shell);
    content_overlay.set_measure_overlay(&results_shell, false);

    let content_column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content_column.set_hexpand(true);
    content_column.set_vexpand(true);
    content_column.append(&content_overlay);
    let music_bar = music.bar.clone();
    content_column.append(&music_bar);

    let drop_target = gtk::Box::new(gtk::Orientation::Vertical, 10);
    drop_target.add_css_class("okp-drop-overlay");
    drop_target.set_halign(gtk::Align::Fill);
    drop_target.set_valign(gtk::Align::Fill);
    drop_target.set_can_target(false);
    drop_target.set_visible(false);
    let drop_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    drop_card.add_css_class("okp-drop-overlay-card");
    drop_card.set_halign(gtk::Align::Center);
    drop_card.set_valign(gtk::Align::Center);
    drop_card.set_vexpand(true);
    let drop_icon = gtk::Image::from_icon_name("okp-document-open-symbolic");
    drop_icon.set_pixel_size(28);
    drop_card.append(&drop_icon);
    let drop_label = gtk::Label::new(Some("Drop files or folders to play"));
    drop_label.add_css_class("okp-drop-overlay-title");
    drop_card.append(&drop_label);
    drop_target.append(&drop_card);

    let column_overlay = gtk::Overlay::new();
    column_overlay.set_hexpand(true);
    column_overlay.set_vexpand(true);
    column_overlay.set_child(Some(&content_column));
    music
        .volume
        .attach_readout_overlay(&column_overlay, &music_bar);
    column_overlay.add_overlay(&drop_target);
    column_overlay.set_measure_overlay(&drop_target, false);
    root.append(&column_overlay);

    let revealer = gtk::Revealer::new();
    revealer.add_css_class("okp-empty-surface");
    revealer.set_halign(gtk::Align::Fill);
    revealer.set_valign(gtk::Align::Fill);
    revealer.set_transition_duration(0);
    revealer.set_transition_type(gtk::RevealerTransitionType::None);
    revealer.set_reveal_child(true);
    revealer.set_child(Some(&root));

    let initial_private = state.borrow().private_session;
    let surface = EmptySurface {
        revealer,
        canvas: root,
        is_dark: Rc::new(Cell::new(initial_dark)),
        top_bar: Rc::clone(&top_bar),
        stack,
        youtube,
        welcome_host,
        home_page: Rc::default(),
        history_host,
        library: Rc::clone(&library),
        music: Rc::clone(&music),
        lead_active: Rc::new(RefCell::new(None)),
        lead_music: Rc::new(RefCell::new(None)),
        layout_class: Rc::new(Cell::new(None)),
        home_movies: Rc::new(RefCell::new((Vec::new(), std::collections::HashMap::new()))),
        home_movies_host: Rc::new(RefCell::new(None)),
        home_rail: Rc::new(RefCell::new(None)),
        home_jellyfin_lead_host: Rc::new(RefCell::new(None)),
        music_owns: Rc::new(Cell::new(false)),
        music_present: Rc::new(Cell::new(false)),
        return_swaps_lanes: Rc::new(Cell::new(false)),
        parked_video: Rc::new(RefCell::new(None)),
        chip_kind: Rc::new(Cell::new(ChipKind::Video)),
        browsing_overlay: Rc::new(Cell::new(false)),
        has_active_media: Rc::new(Cell::new(false)),
        page: Rc::new(Cell::new(IdlePage::Welcome)),
        private_session: Rc::new(Cell::new(initial_private)),
        welcome_scrolled: Rc::new(Cell::new(false)),
        history_scrolled: Rc::new(Cell::new(false)),
        model: Rc::new(RefCell::new(None)),
        history_model: Rc::new(RefCell::new(None)),
        facts,
        history_update: Rc::new(RefCell::new(None)),
        history_fill: Rc::new(RefCell::new(None)),
        preparing: Rc::new(Cell::new(false)),
        is_preview_substrate: Rc::new(Cell::new(false)),
        drop_target,
        stale: Rc::new(Cell::new(true)),
        inputs: Rc::new(Cell::new(None)),
    };

    // Resize sync for the top bar (tab fold < 640px, command width, results width) and for
    // the pages that are one column in a narrow window.
    {
        let resize_surface = surface.clone();
        window.connect_default_width_notify(move |_| {
            resize_surface.sync_shell_chrome();
        });
        let resize_surface = surface.clone();
        let resize_state = Rc::clone(&state);
        let resize_toast = Rc::clone(&status_toast);
        window.connect_realize(move |window| {
            if let Some(surface) = window.surface() {
                let resize_surface = resize_surface.clone();
                let resize_state = Rc::clone(&resize_state);
                let resize_toast = Rc::clone(&resize_toast);
                let resize_window = window.downgrade();
                let last_w = Cell::new(-1);
                surface.connect_layout(move |_, width, _| {
                    if last_w.replace(width) != width {
                        let s = resize_surface.clone();
                        let state = Rc::clone(&resize_state);
                        let toast = Rc::clone(&resize_toast);
                        let window = resize_window.clone();
                        glib::idle_add_local_once(move || {
                            s.sync_shell_chrome();
                            if let Some(window) = window.upgrade() {
                                s.sync_page_layout(width, &window, &state, toast);
                            }
                        });
                    }
                });
            }
        });
    }

    let played_surface = surface.clone();
    surface.youtube.on_played.replace(Some(Box::new(move || {
        played_surface.music_owns.set(false);
        played_surface.return_swaps_lanes.set(false);
        played_surface.close_browse();
    })));

    // Tabs and narrow fold dropdown.
    for (page, button) in top_bar.tab_buttons.iter().chain(top_bar.fold_items.iter()) {
        let page = *page;
        let tab_surface = surface.clone();
        let tab_parent = window.clone();
        let tab_state = Rc::clone(&state);
        let tab_toast = Rc::clone(&status_toast);
        button.connect_clicked(move |_| {
            tab_surface.show_tab(
                page,
                &tab_parent,
                Rc::clone(&tab_state),
                Rc::clone(&tab_toast),
            );
        });
    }

    // Private session chip (click ends private session) and More menu toggle.
    let toggle_private = {
        let priv_surface = surface.clone();
        let priv_state = Rc::clone(&state);
        let priv_parent = window.clone();
        let priv_toast = Rc::clone(&status_toast);
        Rc::new(move |desired: bool| {
            if priv_state.borrow().private_session != desired {
                crate::playback::switch_private_session(&priv_state);
                priv_surface.sync_private(desired);
                priv_surface.mark_stale();
                priv_surface.refresh(&priv_parent, &priv_state, Rc::clone(&priv_toast));
                if !desired {
                    priv_surface.library.auto_restore_and_fetch_home_movies();
                    priv_surface.library.resume_queue(None);
                }
            }
        })
    };
    {
        let end_priv = Rc::clone(&toggle_private);
        top_bar
            .private_chip
            .connect_clicked(move |_| end_priv(false));
    }
    {
        let flip_priv = Rc::clone(&toggle_private);
        let priv_state = Rc::clone(&state);
        top_bar.more.private.connect_clicked(move |_| {
            let next = !priv_state.borrow().private_session;
            flip_priv(next);
        });
    }

    // The menu names the keys that are bound now, read again each time it opens.
    {
        let hint_state = Rc::clone(&state);
        let hint_bar = Rc::clone(&top_bar);
        let sync_hints = move || {
            let state = hint_state.borrow();
            let open_file = shortcut_hint(&state.settings, ShortcutAction::OpenFile);
            // Ctrl+O always opens a file; where Open File has its own key, that key is shown.
            hint_bar.more.set_hints(
                if open_file.is_empty() {
                    "Ctrl+O"
                } else {
                    &open_file
                },
                &shortcut_hint(&state.settings, ShortcutAction::OpenUrl),
                &shortcut_hint(&state.settings, ShortcutAction::OpenSettings),
            );
        };
        sync_hints();
        top_bar
            .more
            .button
            .connect_notify_local(Some("active"), move |_, _| sync_hints());
    }

    // More menu actions.
    {
        let open_parent = window.clone();
        let open_state = Rc::clone(&state);
        let open_toast = Rc::clone(&status_toast);
        top_bar.more.open_file.connect_clicked(move |_| {
            open_media_dialog(&open_parent, Rc::clone(&open_state), Rc::clone(&open_toast));
        });
    }
    {
        let url_parent = window.clone();
        let url_state = Rc::clone(&state);
        top_bar.more.open_url.connect_clicked(move |_| {
            open_url_dialog(&url_parent, Rc::clone(&url_state));
        });
    }
    {
        let set_parent = window.clone();
        let set_state = Rc::clone(&state);
        let set_toast = Rc::clone(&status_toast);
        top_bar.more.settings.connect_clicked(move |_| {
            open_settings_window(&set_parent, Rc::clone(&set_state), Rc::clone(&set_toast));
        });
    }
    {
        let key_parent = window.clone();
        let key_state = Rc::clone(&state);
        let key_toast = Rc::clone(&status_toast);
        top_bar.more.shortcuts.connect_clicked(move |_| {
            open_settings_window_at_page(
                &key_parent,
                Rc::clone(&key_state),
                Rc::clone(&key_toast),
                Some(SettingsPage::Shortcuts),
            );
        });
    }
    {
        let fb_parent = window.clone();
        let fb_state = Rc::clone(&state);
        top_bar.feedback_button.connect_clicked(move |_| {
            crate::feedback::open(&fb_parent, &fb_state);
        });
    }
    {
        let fb_parent = window.clone();
        let fb_state = Rc::clone(&state);
        top_bar.more.feedback.connect_clicked(move |_| {
            crate::feedback::open(&fb_parent, &fb_state);
        });
    }
    {
        let about_parent = window.clone();
        let about_state = Rc::clone(&state);
        let about_toast = Rc::clone(&status_toast);
        top_bar.more.about.connect_clicked(move |_| {
            open_settings_window_at_page(
                &about_parent,
                Rc::clone(&about_state),
                Rc::clone(&about_toast),
                Some(SettingsPage::About),
            );
        });
    }

    // Parked now-playing chip: body returns to media, play toggles play/pause.
    {
        let chip_surface = surface.clone();
        let chip_state = Rc::clone(&state);
        top_bar
            .chip
            .body
            .connect_clicked(move |_| match chip_surface.chip_kind.get() {
                ChipKind::Video => chip_surface.close_browse(),
                ChipKind::Music => chip_surface.show_now_playing(),
                ChipKind::ParkedVideo => {
                    return_to_parked_video(&chip_surface, &chip_state);
                }
            });
    }
    {
        let play_surface = surface.clone();
        let play_state = Rc::clone(&state);
        top_bar
            .chip
            .play
            .connect_clicked(move |_| match play_surface.chip_kind.get() {
                ChipKind::Video => toggle_play_pause(&play_state),
                ChipKind::Music => crate::music_lane::toggle_music(&play_state),
                ChipKind::ParkedVideo => {
                    return_to_parked_video(&play_surface, &play_state);
                }
            });
    }

    // Command field: search History/Library, open pasted URLs first, Open file… always available.
    {
        let on_active_surface = surface.clone();
        top_bar.command.set_on_active(Rc::new(move |_| {
            on_active_surface.sync_shell_chrome();
        }));
    }
    {
        let cmd_state = Rc::clone(&state);
        let cmd_surface = surface.clone();
        top_bar.command.set_provider(Rc::new(move |query| {
            let mut rows = Vec::new();
            if let Some(url) = okp_core::command_field::link(query) {
                rows.push(crate::top_bar::CommandRow {
                    leading: crate::top_bar::CommandLeading::Icon("okp-insert-link-symbolic"),
                    title: "Open link".to_owned(),
                    detail: okp_core::command_field::link_display(url),
                    group: "",
                    hint: "Enter".to_owned(),
                    action: crate::top_bar::CommandAction::OpenLink(url.to_owned()),
                });
            }
            let trimmed = query.trim();
            if !trimmed.is_empty() {
                if "youtube".starts_with(&trimmed.to_lowercase()) {
                    rows.push(crate::top_bar::CommandRow {
                        leading: crate::top_bar::CommandLeading::Icon("okp-insert-link-symbolic"),
                        title: "YouTube".into(),
                        detail: "Browse videos".into(),
                        group: "",
                        hint: String::new(),
                        action: crate::top_bar::CommandAction::Youtube,
                    });
                }
                let history_items = cmd_state.borrow().history.welcome_shelf(60);
                if let okp_core::recents_shelf::WelcomeShelf::Items(mut items) = history_items {
                    let permit =
                        crate::thumbnails::PosterPermit::now(cmd_state.borrow().private_session);
                    cmd_surface
                        .facts
                        .ask(items.iter().map(|item| (item.clone(), permit)));
                    cmd_surface.facts.take_in();
                    let available: Vec<bool> = items
                        .iter_mut()
                        .map(|item| cmd_surface.facts.apply(item))
                        .collect();
                    let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
                    for idx in okp_core::command_field::search(trimmed, titles, 5) {
                        let item = &items[idx];
                        rows.push(crate::top_bar::CommandRow {
                            leading: crate::top_bar::CommandLeading::Thumb(
                                Box::new(item.clone()),
                                available[idx],
                            ),
                            title: item.title.clone(),
                            detail: crate::home_view::item_meta(item),
                            group: "History",
                            hint: String::new(),
                            action: crate::top_bar::CommandAction::History(item.source()),
                        });
                    }
                }
                for album in cmd_surface.music.search_albums(trimmed, 4) {
                    rows.push(crate::top_bar::CommandRow {
                        leading: crate::top_bar::CommandLeading::Cover {
                            texture: album.texture,
                            album: album.title.clone(),
                            artist: album.artist,
                        },
                        title: album.title,
                        detail: album.detail,
                        group: "Music",
                        hint: String::new(),
                        action: crate::top_bar::CommandAction::Album(album.id),
                    });
                }
                let (movies, _) = cmd_surface.home_movies.borrow().clone();
                let movie_titles: Vec<&str> = movies.iter().map(|m| m.title.as_str()).collect();
                for idx in okp_core::command_field::search(trimmed, movie_titles, 4) {
                    let m = &movies[idx];
                    rows.push(crate::top_bar::CommandRow {
                        leading: crate::top_bar::CommandLeading::Icon(
                            "okp-video-x-generic-symbolic",
                        ),
                        title: m.title.clone(),
                        detail: if m.episode.is_some() {
                            "Jellyfin  ·  Episode".to_owned()
                        } else {
                            "Jellyfin  ·  Movie".to_owned()
                        },
                        group: "Library",
                        hint: String::new(),
                        action: crate::top_bar::CommandAction::Movie {
                            id: m.id.clone(),
                            position: m.position.unwrap_or(0.0),
                        },
                    });
                }
            }
            rows.push(crate::top_bar::CommandRow {
                leading: crate::top_bar::CommandLeading::Icon("okp-document-open-symbolic"),
                title: "Open file…".to_owned(),
                detail: "Video, music or a folder".to_owned(),
                group: "",
                hint: {
                    let key = shortcut_hint(&cmd_state.borrow().settings, ShortcutAction::OpenFile);
                    if key.is_empty() {
                        "Ctrl+O".to_owned()
                    } else {
                        key
                    }
                },
                action: crate::top_bar::CommandAction::OpenFile,
            });
            rows
        }));
    }
    {
        let act_parent = window.clone();
        let act_state = Rc::clone(&state);
        let act_toast = Rc::clone(&status_toast);
        let act_surface = surface.clone();
        top_bar
            .command
            .set_activator(Rc::new(move |action| match action {
                crate::top_bar::CommandAction::Youtube => act_surface.show_youtube(),
                crate::top_bar::CommandAction::OpenLink(url) => {
                    if let Some(notice) = route_open_url_text(&act_state, url) {
                        act_toast.show(&notice);
                    } else {
                        act_surface.close_browse();
                    }
                }
                crate::top_bar::CommandAction::History(source) => {
                    if open_listed(&act_state, &act_toast, &source) {
                        act_surface.close_browse();
                    }
                }
                crate::top_bar::CommandAction::Album(id) => {
                    act_surface.music.open_album_by_id(&id);
                    act_surface.show_music();
                }
                crate::top_bar::CommandAction::Movie { id, position } => {
                    act_surface.library.play_home_movie(id, position);
                }
                crate::top_bar::CommandAction::OpenFile => {
                    open_media_dialog(&act_parent, Rc::clone(&act_state), Rc::clone(&act_toast));
                }
            }));
    }

    // Library: what "This computer" offers while no server is connected.
    {
        let music_surface = surface.clone();
        let file_parent = window.clone();
        let file_state = Rc::clone(&state);
        let file_toast = Rc::clone(&status_toast);
        library.set_local_actions(
            Rc::new(move || music_surface.show_music()),
            Rc::new(move || {
                open_media_dialog(&file_parent, Rc::clone(&file_state), Rc::clone(&file_toast));
            }),
        );
    }

    // Library & Music callbacks.
    {
        let movies_surface = surface.clone();
        library.set_on_home_movies(Rc::new(move |movies, textures| {
            movies_surface.set_home_movies(movies.to_vec(), textures.clone());
        }));
    }
    {
        music.set_library(&library);
        let music_ref = Rc::clone(&music);
        library.set_on_music_albums(Rc::new(move |albums, textures| {
            music_ref.set_remote_albums(albums.to_vec(), textures.clone());
        }));
    }
    let played_surface = surface.clone();
    library.set_on_played(Rc::new(move |lane| match lane {
        okp_core::media_lanes::MediaLane::Video => {
            played_surface.music_owns.set(false);
            played_surface.return_swaps_lanes.set(false);
            played_surface.close_browse();
        }
        okp_core::media_lanes::MediaLane::Music => played_surface.show_now_playing(),
    }));
    {
        let nav_surface = surface.clone();
        music.set_nav(Rc::new(move |target| match target {
            crate::music_view::MusicNav::Music => nav_surface.show_music(),
            crate::music_view::MusicNav::NowPlaying => nav_surface.show_now_playing(),
        }));
    }

    {
        let (news_surface, news_state) = (surface.clone(), Rc::clone(&state));
        let (news_parent, news_toast) = (window.downgrade(), Rc::clone(&status_toast));
        surface.facts.set_news(move || {
            if let Some(parent) = news_parent.upgrade() {
                news_surface.disk_answered(&parent, &news_state, &news_toast);
            }
        });
    }
    surface.refresh(window, &state, Rc::clone(&status_toast));
    if !state.borrow().private_session
        && env::var("OKP_WELCOME_STATE").ok().as_deref() != Some("empty")
    {
        library.auto_restore_and_fetch_home_movies();
    }
    surface
}

/// The now-playing chip brings back the film a song parked. A film of the library may take a
/// moment; the page on screen stays until it opens.
fn return_to_parked_video(surface: &EmptySurface, state: &Rc<RefCell<PlayerState>>) {
    use crate::music_lane::LaneReturn;
    let returned = crate::music_lane::swap_lanes(state);
    if returned == LaneReturn::Opening {
        return;
    }
    if returned == LaneReturn::Swapped {
        surface.music_owns.set(false);
        surface.return_swaps_lanes.set(false);
    }
    surface.close_browse();
}

/// Window action that leaves a playing video for the browse pages.
pub(crate) const BROWSE_ACTION: &str = "browse";

/// Enable the way back to browsing only while a video owns the window.
pub(crate) fn set_browse_action_enabled(window: &gtk::ApplicationWindow, enabled: bool) {
    if let Some(action) = window
        .lookup_action(BROWSE_ACTION)
        .and_downcast::<gtk::gio::SimpleAction>()
        && action.is_enabled() != enabled
    {
        action.set_enabled(enabled);
    }
}

/// Leave the video for the browse pages, if one owns the window. Playback continues.
pub(crate) fn browse_from_video(window: &gtk::ApplicationWindow) -> bool {
    let Some(action) = window.lookup_action(BROWSE_ACTION) else {
        return false;
    };
    if !action.is_enabled() {
        return false;
    }
    action.activate(None);
    true
}

/// Theme the window root. Over a picture the chrome is always the dark glass, so the
/// transport, the drawer and the title stay legible on any frame; the browse pages carry
/// the palette's own light or dark class on their canvas.
pub(crate) fn sync_root_theme_classes(root: &gtk::Overlay, showing_video: bool, theme_dark: bool) {
    let dark = showing_video || theme_dark;
    if dark == root.has_css_class("is-dark") && dark != root.has_css_class("is-light") {
        return;
    }
    if dark {
        root.add_css_class("is-dark");
        root.remove_css_class("is-light");
    } else {
        root.add_css_class("is-light");
        root.remove_css_class("is-dark");
    }
}

pub(crate) fn playback_animations_enabled() -> bool {
    env::var_os("OKP_REDUCED_MOTION").is_none()
        && gtk::Settings::default()
            .map(|settings| settings.property::<bool>("gtk-enable-animations"))
            .unwrap_or(true)
}

pub(crate) fn idle_theme_is_dark() -> bool {
    match env::var("OKP_IDLE_THEME").ok().as_deref() {
        Some("light") => false,
        Some("dark") => true,
        _ => palette::active_palette().is_dark(),
    }
}

pub(crate) fn idle_theme_is_high_contrast() -> bool {
    env::var("GTK_THEME")
        .ok()
        .map(|name| name.to_ascii_lowercase().contains("highcontrast"))
        .unwrap_or(false)
        || gtk::Settings::default()
            .and_then(|settings| settings.gtk_theme_name())
            .map(|name| name.to_ascii_lowercase().contains("highcontrast"))
            .unwrap_or(false)
}

fn apply_gtk_theme_preview() {
    // Drive the same GtkSettings property GNOME uses so visual smoke exercises
    // production theme resolution instead of only swapping app CSS classes.
    let prefer_dark = match env::var("OKP_GTK_THEME_PREVIEW").ok().as_deref() {
        Some("light") => Some(false),
        Some("dark") => Some(true),
        _ => None,
    };
    if let (Some(settings), Some(prefer_dark)) = (gtk::Settings::default(), prefer_dark) {
        settings.set_gtk_application_prefer_dark_theme(prefer_dark);
    }
}

#[cfg(test)]
pub(crate) fn app_icon_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    candidates.push(PathBuf::from(
        "/usr/share/icons/hicolor/scalable/apps/com.befeast.okplayer.svg",
    ));
    if let Ok(exe) = env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.join("com.befeast.okplayer.svg"));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packaging/linux/com.befeast.okplayer.svg"),
    );
    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{on_gtk_thread, settle_main_loop, test_application};

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_fit_asked_for_too_early_waits_for_the_window_to_be_on_a_monitor() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .build();
            let bounds = Rc::new(RefCell::new(None));
            let dimensions = VideoDimensions {
                width: 640,
                height: 360,
            };
            remember_loaded_url(&state, "https://example.com/film.mp4".to_owned());
            assert!(observe_initial_window_fit(&state, Some(dimensions)));
            assert!(take_window_fit_when_placed(&window, &bounds, &state, false).is_none());
            window.present();
            settle_main_loop(20);
            let covered = true;
            assert!(take_window_fit_when_placed(&window, &bounds, &state, covered).is_none());
            assert!(take_window_fit_when_placed(&window, &bounds, &state, false).is_some());
            assert!(take_window_fit_when_placed(&window, &bounds, &state, false).is_none());
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_window_takes_the_shape_of_the_video_with_or_without_reported_bounds() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            // A fresh window for every fit, so no result comes from the one before it.
            let fitted = |video: window_fit::WindowSize, bounds: Option<PlayerWindowBounds>| {
                let window = gtk::ApplicationWindow::builder()
                    .application(&test_application())
                    .default_width(700)
                    .default_height(500)
                    .build();
                let bounds = Rc::new(RefCell::new(bounds));
                assert!(
                    !player_window_fit_area_available(&window, &bounds),
                    "a window that is on no monitor yet has to wait"
                );
                window.present();
                settle_main_loop(20);
                assert!(player_window_fit_area_available(&window, &bounds));
                fit_player_window_to_video(
                    &window,
                    &state,
                    &bounds,
                    video,
                    PlayerWindowFitRequest::Initial,
                );
                let size = window.default_size();
                window.destroy();
                settle_main_loop(5);
                size
            };
            let small = window_fit::WindowSize {
                width: 640,
                height: 360,
            };
            assert_eq!(
                fitted(small, None),
                (640, 360),
                "a desktop that has not reported its bounds yet still gets the fit"
            );

            let huge = window_fit::WindowSize {
                width: 7680,
                height: 4320,
            };
            let monitor = gdk::Display::default()
                .and_then(|display| display.monitors().item(0).and_downcast::<gdk::Monitor>())
                .expect("a monitor")
                .geometry();
            let (width, height) = fitted(huge, None);
            assert!(
                width <= monitor.width() && height <= monitor.height(),
                "{width}x{height} does not fit the monitor"
            );
            let room = window_fit::WindowSize {
                width: monitor.width() * 3 / 4,
                height: monitor.height() * 3 / 4,
            };
            let (bounded, _) = fitted(
                huge,
                Some(PlayerWindowBounds {
                    monitor: None,
                    size: room,
                }),
            );
            assert!(
                bounded < width && bounded <= room.width,
                "{bounded} ignores the room of {} the desktop reported",
                room.width
            );
        });
    }
}
