//! What a person meets in the first minutes: pausing and leaving for Home, a file that does
//! not open, a song, the command palette, mute, and a season of episodes.

use super::*;

fn player(root: &Path) -> Rc<RefCell<PlayerState>> {
    Rc::new(RefCell::new(PlayerState {
        settings: settings::SettingsStore::open_at(root.join("settings.json")),
        history: history::HistoryStore::open_test(root.join("history.json")),
        ..PlayerState::default()
    }))
}

fn paused_at_start() -> PlaybackState {
    PlaybackState {
        paused: true,
        ..PlaybackState::default()
    }
}

/// The browse pages under the canvas layers, stacked as the player window stacks them.
struct Stage {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    surface: EmptySurface,
    lyrics: LyricsSurface,
    cues: MediaStateOverlay,
}

impl Stage {
    fn new(state: Rc<RefCell<PlayerState>>) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .default_width(1000)
            .default_height(700)
            .build();
        let toast = Rc::new(StatusToast::new());
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        let panel = gtk::Button::new();
        let lyrics = build_lyrics_surface(
            Rc::clone(&state),
            LyricsQueueTarget {
                panel_toggle: panel.clone(),
                up_next_tab: panel,
                panel_visible: Rc::new(Cell::new(false)),
                panel_mode: Rc::new(Cell::new(SidePanelMode::UpNext)),
            },
        );
        let cues = MediaStateOverlay::new(&window, Rc::clone(&state), Rc::clone(&toast));
        let root = gtk::Overlay::new();
        root.set_child(Some(&gtk::DrawingArea::new()));
        root.add_overlay(surface.widget());
        root.add_overlay(lyrics.widget());
        root.add_overlay(cues.widget());
        window.set_child(Some(&root));
        window.present();
        surface.refresh(&window, &state, Rc::clone(&toast));
        settle_main_loop(20);
        Self {
            window,
            state,
            toast,
            surface,
            lyrics,
            cues,
        }
    }

    /// The part of an engine poll that decides what covers the canvas.
    fn poll(&self, playback: PlaybackState) -> CanvasLayers {
        self.surface.set_has_media(true);
        let layers = current_canvas_layers(&self.state, &self.surface, false, true, Some(playback));
        self.lyrics.update(&self.state, layers.lyrics);
        self.cues.update(layers, true, None, None, None, false);
        settle_main_loop(25);
        layers
    }

    fn covers_the_player(&self) -> bool {
        self.surface.is_browsing_overlay()
    }

    fn open_home(&self) {
        self.surface.open_browse(
            IdlePage::Welcome,
            &self.window,
            Rc::clone(&self.state),
            Rc::clone(&self.toast),
        );
        settle_main_loop(20);
    }

    /// Whether a press in the middle of the History tab reaches the tab.
    fn history_tab_takes_a_press(&self) -> bool {
        let tab = descendants_with_class(self.surface.widget().upcast_ref(), "okp-topbar-tab")
            .into_iter()
            .find(|tab| {
                find_descendant::<gtk::Label>(tab).is_some_and(|label| label.text() == "History")
            })
            .expect("Home shows the History tab");
        let bounds = tab.compute_bounds(&self.window).expect("a mapped tab");
        let hit = self.window.pick(
            f64::from(bounds.x() + bounds.width() / 2.0),
            f64::from(bounds.y() + bounds.height() / 2.0),
            gtk::PickFlags::DEFAULT,
        );
        hit.is_some_and(|hit| hit == tab || hit.is_ancestor(&tab))
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn home_stays_visible_and_clickable_over_failed_paused_and_playing_media() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        state.borrow_mut().current_file = Some(root.path().join("film.mkv"));
        let stage = Stage::new(Rc::clone(&state));

        state.borrow_mut().media_load_state = network_media::MediaLoadState::Failed;
        let failed = stage.poll(PlaybackState::default());
        assert_eq!(failed.cue, Some(CanvasCue::Failed));
        assert!(
            stage.cues.revealer.reveals_child(),
            "the canvas shows the failure"
        );
        stage.open_home();
        stage.poll(PlaybackState::default());
        assert!(
            !stage.cues.revealer.reveals_child(),
            "the failure card must not cover Home"
        );
        assert!(
            stage.history_tab_takes_a_press(),
            "a failed open blocked Home"
        );

        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        stage.poll(paused_at_start());
        assert!(!stage.cues.revealer.reveals_child(), "PAUSED covered Home");

        state.borrow_mut().current_file = Some(root.path().join("song.flac"));
        stage.poll(PlaybackState::default());
        assert!(!stage.lyrics.widget().is_visible(), "lyrics covered Home");
        assert!(stage.history_tab_takes_a_press(), "a song blocked Home");

        stage.surface.close_browse();
        stage.poll(PlaybackState::default());
        assert!(
            stage.lyrics.widget().is_visible(),
            "the song shows its lyrics again"
        );
        stage.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_failed_album_track_keeps_its_page_usable_around_the_card() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        state.borrow_mut().current_file = Some(root.path().join("track.mp3"));
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Failed;
        let stage = Stage::new(state);
        stage.surface.sync_music_lanes(true, false, None);
        stage.surface.show_music();
        stage.surface.set_has_media(true);

        let layers = stage.poll(PlaybackState::default());

        assert_eq!(layers.cue, Some(CanvasCue::Failed));
        assert!(
            stage.cues.revealer.reveals_child(),
            "the album says what failed"
        );
        assert!(
            stage.history_tab_takes_a_press(),
            "the card blocked the page"
        );
        let retry = &stage.cues.retry_button;
        let bounds = retry.compute_bounds(&stage.window).unwrap();
        let hit = stage
            .window
            .pick(
                f64::from(bounds.x() + bounds.width() / 2.0),
                f64::from(bounds.y() + bounds.height() / 2.0),
                gtk::PickFlags::DEFAULT,
            )
            .unwrap();
        assert!(
            &hit == retry || hit.is_ancestor(retry),
            "Retry must be pressable"
        );
        stage.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_command_palette_takes_the_keys_while_open_and_gives_them_back() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let window = gtk::ApplicationWindow::builder()
            .default_width(900)
            .default_height(700)
            .build();
        let more = gtk::MenuButton::new();
        let popover = gtk::Popover::new();
        more.set_popover(Some(&popover));
        window.set_child(Some(&more));
        window.present();
        settle_main_loop(20);
        let reach = PlayerCommandReach {
            play: gtk::Button::new(),
            screenshot: gtk::Button::new(),
            fullscreen: gtk::Button::new(),
            chapters: gtk::Button::new(),
            window_bounds: Rc::new(RefCell::new(None)),
        };
        let populate = || {
            populate_command_popover(
                &popover,
                &window,
                Rc::clone(&state),
                Rc::new(StatusToast::new()),
                &reach,
                PlayerCommandSurface::More,
            );
        };

        popover.popup();
        populate();
        assert!(
            focus_owns_space(&window),
            "the open palette must own the keys at once, not when the main loop is idle"
        );
        popover.popdown();
        settle_main_loop(40);
        assert!(
            !focus_owns_space(&window),
            "the closed palette kept the keys"
        );

        // Closed before the main loop had a quiet moment, as behind a busy video.
        popover.popup();
        populate();
        popover.popdown();
        settle_main_loop(40);
        assert!(
            !focus_owns_space(&window),
            "a palette closed at once left every player shortcut dead"
        );
        window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_hidden_text_field_does_not_own_the_shortcuts() {
    on_gtk_thread(|| {
        let window = gtk::Window::new();
        let more = gtk::MenuButton::new();
        let popover = gtk::Popover::new();
        let entry = gtk::Entry::new();
        popover.set_child(Some(&entry));
        more.set_popover(Some(&popover));
        window.set_child(Some(&more));
        window.present();
        settle_main_loop(20);

        entry.grab_focus();
        assert!(
            gtk::prelude::GtkWindowExt::focus(&window)
                .is_some_and(|focus| focus.is_ancestor(&entry)),
            "the closed popover's field holds the window focus"
        );
        assert!(!focus_owns_space(&window));

        popover.popup();
        settle_main_loop(20);
        entry.grab_focus();
        assert!(
            focus_owns_space(&window),
            "a field on screen keeps its keys"
        );
        window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_stylesheet_names_only_properties_gtk_knows() {
    on_gtk_thread(|| {
        let unknown = Rc::new(RefCell::new(Vec::new()));
        let provider = gtk::CssProvider::new();
        let seen = Rc::clone(&unknown);
        provider.connect_parsing_error(move |_, section, error| {
            if error.message().contains("No property named") {
                seen.borrow_mut()
                    .push(format!("{}: {error}", section.to_str()));
            }
        });
        provider.load_from_data(&css::stylesheet());
        assert_eq!(*unknown.borrow(), Vec::<String>::new());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_transport_arrows_name_what_they_step_through() {
    on_gtk_thread(|| {
        let (previous, next) = (gtk::Button::new(), gtk::Button::new());
        for (step, enabled, tips) in [
            (
                Some(chapter_math::TransportStep::Item),
                true,
                ("Previous item", "Next item"),
            ),
            (
                Some(chapter_math::TransportStep::Chapter),
                true,
                ("Previous chapter", "Next chapter"),
            ),
            (None, false, ("Previous chapter", "Next chapter")),
        ] {
            sync_transport_buttons(&previous, &next, step);
            assert_eq!(
                (previous.is_sensitive(), next.is_sensitive()),
                (enabled, enabled)
            );
            assert_eq!(previous.tooltip_text().as_deref(), Some(tips.0));
            assert_eq!(next.tooltip_text().as_deref(), Some(tips.1));
        }
    });
}

#[test]
fn the_transport_steps_through_a_season_that_has_no_chapters() {
    let state = Rc::new(RefCell::new(PlayerState::default()));
    assert_eq!(transport_step(&state.borrow()), None);
    let episodes = ["/show/e01.mkv", "/show/e02.mkv", "/show/e03.mkv"]
        .map(|path| PlaylistItem::Local(PathBuf::from(path)));
    assert!(play_list(&state, episodes.to_vec()));
    assert_eq!(
        transport_step(&state.borrow()),
        Some(chapter_math::TransportStep::Item)
    );

    step_transport(&state, 1);

    assert_eq!(
        state.borrow().current_file.as_deref(),
        Some(Path::new("/show/e02.mkv"))
    );
    step_transport(&state, -1);
    assert_eq!(
        state.borrow().current_file.as_deref(),
        Some(Path::new("/show/e01.mkv"))
    );
}

#[test]
fn steps_of_a_slider_are_written_once_it_rests() {
    use okp_core::settings_store::PictureAdjustment;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let state = player(root.path());
    for volume in [60.0, 65.0, 70.0] {
        set_volume_from_ui(&state, volume);
    }
    let brightness = PictureAdjustment::Brightness;
    let mut state = state.borrow_mut();
    assert_eq!(
        set_picture_adjustment(&mut state, brightness, 10.0),
        Ok(10.0)
    );
    assert!(save_due_settings(&mut state, Instant::now()));
    assert!(!path.exists(), "every step waited for the disk");

    let rested = Instant::now() + Duration::from_secs(1);
    assert!(save_due_settings(&mut state, rested));
    let saved = settings::SettingsStore::open_at(path.clone());
    assert_eq!((saved.volume(), saved.brightness()), (70.0, 10.0));

    // A failure is told for the picture, and only logged for the volume.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    set_picture_adjustment(&mut state, brightness, 20.0).unwrap();
    save_settings_soon(&mut state, false); // a step of the volume right after it
    assert!(!save_due_settings(
        &mut state,
        rested + Duration::from_secs(1)
    ));
    save_settings_soon(&mut state, false);
    assert!(save_due_settings(
        &mut state,
        rested + Duration::from_secs(1)
    ));
}

#[test]
fn a_mute_does_not_replace_the_saved_volume() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());
    state.borrow_mut().mpv = Some(Mpv::new().expect("libmpv is required"));
    set_volume_from_ui(&state, 70.0);

    toggle_volume_mute(&state);

    assert!(state.borrow().volume_state.is_muted());
    let next_launch = || {
        assert!(save_settings_now(&mut state.borrow_mut()));
        settings::SettingsStore::open_at(root.path().join("settings.json"))
    };
    assert_eq!(
        next_launch().volume(),
        70.0,
        "the next launch opened silent"
    );

    toggle_volume_mute(&state);
    assert_eq!(state.borrow().volume_state.level(), 70.0);
    assert_eq!(next_launch().volume(), 70.0);
}

#[test]
fn media_that_failed_to_open_is_not_shown_as_playing() {
    let state = PlayerState {
        current_file: Some(PathBuf::from("/films/broken.mkv")),
        media_load_state: network_media::MediaLoadState::Failed,
        ..PlayerState::default()
    };
    // The idle engine reports itself unpaused.
    let engine = Some(PlaybackState::default());

    let shown = presented_playback(&state, engine);

    assert!(shown.is_some_and(|playback| playback.paused));
    assert_ne!(
        mpris_snapshot_from_state(&state, shown).playback_status(),
        "Playing"
    );
    let playing = PlayerState {
        media_load_state: network_media::MediaLoadState::Playing,
        ..state
    };
    assert!(presented_playback(&playing, engine).is_some_and(|playback| !playback.paused));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn media_opened_from_outside_comes_forward_over_home() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let film = root.path().join("film.mkv");
        load_media_path(&state, film);
        let stage = Stage::new(Rc::clone(&state));
        let shown = Cell::new(state.borrow().player_open_serial);
        stage.poll(paused_at_start());
        stage.open_home();
        bring_player_forward(&state, &stage.surface, &shown);
        assert!(
            stage.covers_the_player(),
            "Home stays until something is opened"
        );

        // The file manager, a drop and Open URL all end in one of these.
        load_media_path(&state, root.path().join("other.mkv"));
        bring_player_forward(&state, &stage.surface, &shown);
        assert!(
            !stage.covers_the_player(),
            "the opened file stayed behind Home"
        );

        stage.open_home();
        load_media_url(&state, "http://127.0.0.1:9/film.mp4".to_owned());
        bring_player_forward(&state, &stage.surface, &shown);
        assert!(
            !stage.covers_the_player(),
            "the opened URL stayed behind Home"
        );

        // A season advancing behind Home does not pull the user out of it.
        let episodes =
            ["e01.mkv", "e02.mkv"].map(|name| PlaylistItem::Local(root.path().join(name)));
        assert!(play_list(&state, episodes.to_vec()));
        bring_player_forward(&state, &stage.surface, &shown);
        stage.open_home();
        assert!(advance_playlist_on_eof(&state));
        bring_player_forward(&state, &stage.surface, &shown);
        assert!(stage.covers_the_player(), "an automatic advance left Home");
        stage.window.destroy();
    });
}

#[test]
fn media_picked_while_another_is_paused_plays_and_a_step_keeps_the_pause() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/OkPlayer.IntegrationTests/fixtures/subtest.mkv");
    let files = ["a.mkv", "b.mkv", "c.mkv"].map(|name| {
        let path = root.path().join(name);
        fs::copy(&fixture, &path).expect("copy the video fixture");
        path
    });
    let state = player(root.path());
    let options = [("loop-file".to_owned(), "inf".to_owned())];
    let mut mpv = Mpv::new_headless_with_options(&options).expect("libmpv is required");
    mpv.start_event_pump_without_audio_devices();
    state.borrow_mut().mpv = Some(mpv);

    let requests = Cell::new(0);
    let expect_pause = |file: Option<&Path>, expected: bool, message: &str| {
        let state = state.borrow();
        let mpv = state.mpv.as_ref().unwrap();
        let request_id = requests.get() + 1;
        requests.set(request_id);
        // A reply to a command queued after the action prevents an old pause from
        // passing a check that should preserve it. Wait for the new file and the
        // published pause itself, since a reply can arrive before the file opens.
        mpv.command_async_with_userdata(
            &["script-message", "okp-test-command-barrier"],
            request_id,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut replied = false;
        let mut ready = file.is_none();
        loop {
            for event in mpv.take_lifecycle_events() {
                match event {
                    MpvEvent::CommandReply {
                        request_id: id,
                        error,
                    } if id == request_id => {
                        assert_eq!(error, 0, "command barrier failed");
                        replied = true;
                    }
                    MpvEvent::PlaybackRestart { path: Some(path) }
                        if file == Some(Path::new(&path)) =>
                    {
                        ready = true;
                    }
                    _ => {}
                }
            }
            let paused = mpv.observed_playback_state().paused;
            if replied && ready && paused == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{message}: file={file:?}, ready={ready}, replied={replied}, paused={paused}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    let pause = || {
        state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .set_paused(true)
            .unwrap();
        expect_pause(None, true, "the current film did not pause");
    };

    load_media_path(&state, files[0].clone());
    expect_pause(Some(&files[0]), false, "the first film did not play");
    pause();
    load_media_path(&state, files[1].clone());
    expect_pause(
        Some(&files[1]),
        false,
        "a file opened over a paused film sat paused",
    );

    pause();
    assert!(play_list(
        &state,
        files.iter().cloned().map(PlaylistItem::Local).collect()
    ));
    expect_pause(Some(&files[0]), false, "a new list sat paused");

    pause();
    assert!(navigate_playlist(&state, 1));
    expect_pause(Some(&files[1]), true, "Next did not keep the pause");

    assert!(jump_playlist_index(&state, 0));
    expect_pause(
        Some(&files[0]),
        false,
        "an item picked in Up Next sat paused",
    );

    pause();
    state.borrow_mut().settings.set_raw_mpv_config("pause=yes");
    load_media_path(&state, files[2].clone());
    expect_pause(Some(&files[2]), true, "pause=yes in mpv.conf did not win");
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_url_that_is_refused_at_once_shows_its_failure_over_home() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        load_media_path(&state, root.path().join("film.mkv"));
        let stage = Stage::new(Rc::clone(&state));
        let shown = Cell::new(state.borrow().player_open_serial);
        stage.poll(paused_at_start());
        stage.open_home();

        // A library stream with no server behind it never reaches the engine.
        load_media_url(&state, "okpjellyfin://example/film.video".to_owned());
        bring_player_forward(&state, &stage.surface, &shown);

        let layers = stage.poll(paused_at_start());
        assert_eq!(
            layers.cue,
            Some(CanvasCue::Failed),
            "the open failed silently behind Home"
        );
        stage.window.destroy();
    });
}

#[test]
fn a_remembered_rotation_is_restored_before_the_first_frame_is_drawn() {
    let film = PathBuf::from("/films/phone.mp4");
    let rotated = VideoGeometry {
        rotation_degrees: 90,
        ..VideoGeometry::default()
    };
    let mpv = Mpv::new().expect("libmpv is required");
    assert_eq!(
        mpv.observed_video_dimensions(),
        None,
        "nothing is drawn yet"
    );
    let state = Rc::new(RefCell::new(PlayerState {
        mpv: Some(mpv),
        current_file: Some(film.clone()),
        pending_preferences: Some((
            PlaylistItem::Local(film),
            history::PlaybackPreferences {
                video_geometry: Some(rotated),
                ..history::PlaybackPreferences::default()
            },
        )),
        ..PlayerState::default()
    }));

    try_pending_playback_preferences(&state);

    assert!(state.borrow().pending_preferences.is_none());
    assert_eq!(state.borrow().video_transform, rotated);
}
