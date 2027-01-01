use super::*;
use crate::tests::{AppStylesheet, test_application};

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn withdrawn_jellyfin_frame_after_sign_out() {
    on_gtk_thread(|| withdraw_frame(false, false, |player| player.library.sign_out()));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn withdrawn_jellyfin_frame_after_sign_out_with_silent_server() {
    on_gtk_thread(|| {
        withdraw_frame(true, true, |player| {
            restore_queue_front(player);
            player.library.sign_out();
            assert!(okp_core::jellyfin::is_resume_placeholder(&player.stream()));
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn withdrawn_jellyfin_frame_after_hiding_adult_content() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            withdraw_frame(paused, false, |player| player.library.set_show_adult(false));
        }
    });
}

/// Register the same successful authorization that a restored queue receives.
fn restore_queue_front(player: &Player) {
    let stream = player.stream();
    let (profile, item, edition) =
        okp_core::jellyfin::resume_pin(&stream).expect("movie reference");
    let waiting = PlaylistItem::Url(
        okp_core::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition,
        }
        .unavailable_row(),
    );
    let list = Playlist::from_items(vec![waiting.clone()], Some(&waiting), false);
    let mut state = player.state.borrow_mut();
    let asked = state.queue_resume.jellyfin_rows(&list, Some(&profile));
    state
        .queue_resume
        .answered(&asked, vec![stream], &list)
        .expect("authorized movie");
}

/// A bright frame makes the video distinguishable from the idle canvas.
fn bright_film(seconds: usize) -> Vec<u8> {
    let frame = [b"FRAME\n".as_slice(), &[220; 16 * 16], &[128; 16 * 16 / 2]].concat();
    [
        b"YUV4MPEG2 W16 H16 F25:1 Ip A1:1 C420jpeg\n",
        frame.repeat(25 * seconds).as_slice(),
    ]
    .concat()
}

fn canvas_pixel(window: &gtk::ApplicationWindow, canvas: &gtk::Overlay) -> Option<u32> {
    let snapshot = gtk::Snapshot::new();
    window.snapshot_child(canvas, &snapshot);
    let bounds = gtk::graphene::Rect::new(0.0, 0.0, canvas.width() as f32, canvas.height() as f32);
    let texture = window
        .renderer()?
        .render_texture(&snapshot.to_node()?, Some(&bounds));
    let stride = texture.width() as usize * 4;
    let mut pixels = vec![0; stride * texture.height() as usize];
    texture.download(&mut pixels, stride);
    let middle = stride * (texture.height() as usize / 2) + texture.width() as usize / 2 * 4;
    Some(u32::from_ne_bytes(pixels[middle..middle + 4].try_into().unwrap()) & 0xffffff)
}

/// The library with one film, and a window with its video and the cover over that.
struct Stage {
    server: Server,
    folder: tempfile::TempDir,
    state: Rc<RefCell<PlayerState>>,
    player: Player,
    root: gtk::Overlay,
    area: gtk::DrawingArea,
    cover: crate::picture_cover::PictureCover,
    window: gtk::ApplicationWindow,
    _css: AppStylesheet,
}

fn stage() -> Stage {
    let server = Server::start_with(vec![film(FILM, "A Night at Sea")], bright_film(120));
    server.change(FILM, |item| item["Tags"] = json!(["Adult"]));
    let folder = tempfile::tempdir().unwrap();
    let state = Rc::new(RefCell::new(PlayerState {
        settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
        history: history::HistoryStore::open_test(folder.path().join("history.json")),
        ..PlayerState::default()
    }));
    let library = LibrarySurface::new(Rc::clone(&state));
    let player = Player::with(&server, folder.path(), Rc::clone(&state), library);
    player.library.set_show_adult(true);
    player.settle();

    let app = test_application();
    let root = gtk::Overlay::new();
    root.add_css_class("okp-root");
    let _css = AppStylesheet::install();
    let area = crate::window::software_video_area();
    root.set_child(Some(&area));
    let cover = crate::picture_cover::PictureCover::new(&state);
    root.add_overlay(cover.widget());
    state.borrow_mut().picture_cover = Some(cover.clone());
    let window = gtk::ApplicationWindow::builder()
        .application(&app)
        .decorated(false)
        .default_width(160)
        .default_height(120)
        .child(&root)
        .build();
    let delivery = Rc::new(RefCell::new(
        crate::launch_args::LaunchDelivery::with_startup(crate::LaunchRequest::Args(
            crate::LaunchArgs::default(),
        )),
    ));
    crate::mpv_bridge::connect_mpv(
        &crate::window::VideoHost::Software(area.clone()),
        &window,
        Rc::clone(&state),
        delivery,
    );
    window.present();
    player.until("software renderer is ready", || {
        state.borrow().mpv.is_some()
    });
    Stage {
        server,
        folder,
        state,
        player,
        root,
        area,
        cover,
        window,
        _css,
    }
}

fn withdraw_frame(paused: bool, silent: bool, withdraw: impl FnOnce(&Player)) {
    let Stage {
        server,
        folder,
        state,
        player,
        root,
        area: _area,
        cover,
        window,
        _css,
    } = stage();
    player.open(FILM);
    let bright = || canvas_pixel(&window, &root).is_some_and(|pixel| pixel > 0xaaaaaa);
    let toast = crate::StatusToast::new();
    // What the window does all the time. The picture can come after the film has loaded, and then only this
    // looks for it.
    let polls = || {
        crate::drain_mpv_events(&state, &toast);
        cover.follow(&state.borrow());
        // Reading a picture takes longer than a frame of the film. With one step of the loop after each,
        // there is always a picture of libmpv to take in first, and the window never draws a frame.
        let end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < end && glib::MainContext::default().iteration(false) {}
    };
    player.until("a bright frame is presented", || {
        polls();
        bright()
    });
    if paused {
        state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .set_paused(true)
            .unwrap();
        player.until("the movie pauses", || {
            state
                .borrow()
                .mpv
                .as_ref()
                .unwrap()
                .observed_playback_state()
                .paused
        });
    }
    assert!(bright(), "the video must have a frame to withdraw");
    server.host.silent.store(silent, Ordering::SeqCst);
    withdraw(&player);
    assert!(
        state
            .borrow()
            .current_url
            .as_deref()
            .is_none_or(okp_core::jellyfin::is_resume_placeholder)
    );
    // No GTK tick, libmpv event drain, or Jellyfin reply between withdrawal and this check.
    assert!(
        cover.widget().is_visible(),
        "the withdrawn frame is still visible"
    );
    // And none of the pictures that are drawn from now on has it.
    let blank = Cell::new(0);
    player.until("the canvas is blank", || {
        polls();
        let pixel = canvas_pixel(&window, &root);
        assert!(pixel.is_none_or(|pixel| pixel < 0x101010), "{pixel:x?}");
        blank.set(blank.get() + usize::from(pixel.is_some()));
        blank.get() > 20
    });
    if silent {
        player.until("the server receives logout without answering", || {
            server
                .host
                .lines
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("/Sessions/Logout"))
        });
        // The fixture records the request before waiting on this flag.
        server.host.silent.store(false, Ordering::SeqCst);
    }

    let song = folder.path().join("song.wav");
    fs::write(&song, wav(10)).unwrap();
    crate::playlist_ops::load_media_path(&state, song);
    player.until("audio playback starts", || {
        polls();
        assert!(!bright(), "the song shows the film");
        let state = state.borrow();
        state.presented_generation == Some(state.source_generation)
    });
    assert!(
        cover.widget().is_visible(),
        "audio must not reveal the old frame"
    );

    let next = folder.path().join("next.mkv");
    fs::write(&next, bright_film(5)).unwrap();
    crate::playlist_ops::load_media_path(&state, next.clone());
    assert_eq!(state.borrow().current_file.as_ref(), Some(&next));
    player.until("a replacement movie becomes visible", || {
        polls();
        bright()
    });
    player.settle();
    state.borrow().mpv.as_ref().unwrap().stop().unwrap();
    player.until("the engine stops before the renderer is destroyed", || {
        state
            .borrow()
            .mpv
            .as_ref()
            .unwrap()
            .observed_playback_state()
            .time_pos
            .is_none()
    });
    window.destroy();
}

/// The film plays in the loop that the window runs in, which looks every 200 ms. The cover goes as soon as
/// there is a picture, also on a busy machine.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_plays_loses_its_cover_in_the_loop_of_the_window() {
    on_gtk_thread(|| {
        let stage = stage();
        stage.player.open(FILM);
        let clock = stage.area.frame_clock().expect("a window on the screen");
        let (frames, begun) = (clock.frame_counter(), Instant::now());
        let (main, uncovered) = (glib::MainLoop::new(None, false), Rc::new(Cell::new(None)));
        let poll = {
            let (state, cover) = (Rc::clone(&stage.state), stage.cover.clone());
            let (main, uncovered) = (main.clone(), Rc::clone(&uncovered));
            let toast = crate::StatusToast::new();
            glib::timeout_add_local(Duration::from_millis(200), move || {
                crate::drain_mpv_events(&state, &toast);
                cover.follow(&state.borrow());
                if !cover.widget().is_visible() {
                    uncovered.set(Some(begun.elapsed()));
                }
                if uncovered.get().is_some() || begun.elapsed() > Duration::from_secs(20) {
                    main.quit();
                }
                glib::ControlFlow::Continue
            })
        };
        main.run();
        poll.remove();
        let frames = clock.frame_counter() - frames;
        let after = uncovered.get();
        eprintln!("uncovered after {after:?}, {frames} frames drawn");
        assert!(
            after.is_some(),
            "the film plays under the cover, {frames} frames drawn"
        );
        let pixel = canvas_pixel(&stage.window, &stage.root);
        assert!(pixel.is_some_and(|pixel| pixel > 0xaaaaaa), "{pixel:x?}");
        let engine = |stop: &dyn Fn(&Mpv)| stop(stage.state.borrow().mpv.as_ref().unwrap());
        engine(&|mpv| mpv.stop().unwrap());
        stage.player.until("the engine stops", || {
            let state = stage.state.borrow();
            let playback = state.mpv.as_ref().unwrap().observed_playback_state();
            playback.time_pos.is_none()
        });
        stage.window.destroy();
    });
}
