use super::*;
use crate::tests::on_gtk_thread;

const LIMIT: Duration = Duration::from_secs(60);
const RED: [u8; 3] = [255, 0, 0];
const BLACK: [u8; 3] = [0, 0, 0];

/// A window whose video area has the last picture of the engine, a red one, and the cover over it.
struct Window {
    window: gtk::Window,
    layers: gtk::Overlay,
    state: Rc<RefCell<PlayerState>>,
    toast: StatusToast,
    root: tempfile::TempDir,
}

impl Window {
    fn new(covered: bool) -> Self {
        Self::with_options(covered, Vec::new())
    }

    fn with_options(covered: bool, mut options: Vec<(String, String)>) -> Self {
        let root = tempfile::tempdir().unwrap();
        options.push(("ao".to_owned(), "null".to_owned()));
        let mut mpv = Mpv::new_headless_with_options(&options).expect("libmpv is required");
        mpv.start_event_pump();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            mpv: Some(mpv),
            ..PlayerState::default()
        }));
        let picture = gtk::DrawingArea::new();
        picture.set_draw_func(|_, cr, _, _| {
            cr.set_source_rgb(1.0, 0.0, 0.0);
            let _ = cr.paint();
        });
        let layers = gtk::Overlay::new();
        layers.set_child(Some(&picture));
        if covered {
            let cover = PictureCover::new(&state);
            layers.add_overlay(cover.widget());
            state.borrow_mut().picture_cover = Some(cover);
        }
        let window = gtk::Window::builder()
            .default_width(320)
            .default_height(180)
            .child(&layers)
            .build();
        crate::css::install_css();
        window.present();
        Self {
            window,
            layers,
            state,
            toast: StatusToast::new(),
            root,
        }
    }

    /// A film of one still picture, with sound.
    fn film(&self, name: &str) -> PathBuf {
        let folder = self.root.path();
        let (picture, sound) = (folder.join("still.png"), folder.join("sound.wav"));
        if !picture.exists() {
            image::RgbImage::new(64, 36).save(&picture).unwrap();
            crate::tests::file_choices::silence(&sound, 60);
        }
        let part = |path: &Path| {
            let path = path.to_str().unwrap();
            format!("%{}%{path},0,30\n", path.len())
        };
        let film = folder.join(name);
        let tracks = format!(
            "# mpv EDL v0\n{}!new_stream\n{}",
            part(&picture),
            part(&sound)
        );
        fs::write(&film, tracks).unwrap();
        film
    }

    fn song(&self) -> PathBuf {
        let song = self.root.path().join("song.wav");
        crate::tests::file_choices::silence(&song, 60);
        song
    }

    fn open(&self, path: &Path) {
        crate::playlist_ops::load_media_path(&self.state, path.to_owned());
    }

    /// The middle of the window as the viewer sees it. While it is laid out there is nothing to see.
    fn seen(&self) -> Option<[u8; 3]> {
        let paintable = gtk::WidgetPaintable::new(Some(&self.layers));
        let (width, height) = (self.layers.width(), self.layers.height());
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
        let node = snapshot.to_node()?;
        // Not with the renderer of the window: with some drivers it keeps a buffer of the graphics card
        // for every picture that is read, and these tests read thousands.
        let renderer = gtk::gsk::CairoRenderer::new();
        renderer.realize(self.window.surface().as_ref()).ok()?;
        let texture = renderer.render_texture(node, None);
        renderer.unrealize();
        let stride = texture.width() as usize * 4;
        let mut bytes = vec![0; stride * texture.height() as usize];
        texture.download(&mut bytes, stride);
        let at = (texture.height() as usize / 2) * stride + stride / 8 * 4;
        Some([bytes[at + 2], bytes[at + 1], bytes[at]]) // BGRA
    }

    fn pixel(&self) -> [u8; 3] {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(pixel) = self.seen() {
                return pixel;
            }
            assert!(Instant::now() < end, "the window is not drawn");
            self.turn();
        }
    }

    /// What was asked for is on the screen with the next frame.
    fn next_frame(&self) {
        let clock = self.layers.frame_clock().expect("a window on the screen");
        let now = clock.frame_counter();
        self.until("the next frame", |window| {
            window.layers.queue_draw(); // a window that stands still has no next one
            clock.frame_counter() > now + 1
        });
    }

    fn turn(&self) {
        crate::track_popovers::drain_mpv_events(&self.state, &self.toast);
        crate::music_lane::sync_loaded(&self.state, playback::has_loaded_media(&self.state));
        if let Some(cover) = self.state.borrow().picture_cover.clone() {
            cover.follow(&self.state.borrow());
        }
        if !glib::MainContext::default().iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + LIMIT;
        while !done(self) {
            assert!(Instant::now() < end, "never happened: {what}");
            self.turn();
        }
    }

    fn for_a_while(&self, look: impl Fn(&Self)) {
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            self.turn();
            look(self);
        }
    }

    fn has_own_picture(&self) -> bool {
        has_own_picture(&self.state.borrow())
    }

    fn plays(&self, path: &Path) -> bool {
        let state = self.state.borrow();
        let place = state
            .mpv
            .as_ref()
            .unwrap()
            .observed_playback_state()
            .time_pos;
        state.current_file.as_deref() == Some(path)
            && state.media_load_state == network_media::MediaLoadState::Playing
            && place.is_some_and(|place| place > 0.1)
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_does_not_show_the_last_picture_of_the_film_before() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        let (film, song) = (window.film("film.mkv"), window.song());
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        window.open(&song);
        window.next_frame();
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
        assert!(window.plays(&song));
        assert_eq!(window.pixel(), BLACK, "a song has no picture");
        // The film is there when the viewer goes back to it.
        window.open(&film);
        window.until("the film again", |window| {
            window.plays(&film) && window.pixel() == RED
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_does_not_show_the_last_picture_of_a_private_film() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        let (film, song) = (window.film("film.mkv"), window.song());
        window.until("the window", |window| window.layers.width() > 0);
        crate::playback::set_private_session(&mut window.state.borrow_mut(), true);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        crate::playback::set_private_session(&mut window.state.borrow_mut(), false);
        window.open(&song);
        window.next_frame();
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
        assert!(window.plays(&song));
        assert_eq!(window.pixel(), BLACK, "a song has no picture");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn music_hides_the_picture_of_a_parked_film_until_it_returns() {
    use okp_core::media_lanes::MediaLane;

    on_gtk_thread(|| {
        let window = Window::new(true);
        let (film, song) = (window.film("film.mkv"), window.song());
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        assert!(crate::music_lane::start_lane(
            &window.state,
            MediaLane::Music,
            vec![PlaylistItem::Local(song.clone())],
            0,
            0.0,
        ));
        window.next_frame();
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
        assert!(window.plays(&song));
        assert_eq!(
            crate::music_lane::swap_lanes(&window.state),
            crate::music_lane::LaneReturn::Swapped
        );
        window.until("the parked film returns", |window| {
            window.plays(&film) && window.pixel() == RED
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_audio_cover_can_replace_the_previous_film_picture() {
    on_gtk_thread(|| {
        let art_dir = tempfile::tempdir().unwrap();
        let art = art_dir.path().join("cover.png");
        let window = Window::with_options(
            true,
            vec![("cover-art-files".into(), art.to_string_lossy().into_owned())],
        );
        let (film, song) = (window.film("film.mkv"), window.song());
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        image::RgbImage::from_pixel(32, 32, image::Rgb([0, 0, 255]))
            .save(&art)
            .unwrap();
        window.open(&song);
        window.until("the song starts", |window| window.plays(&song));
        window.for_a_while(|window| {
            assert!(window.pixel() == BLACK || window.has_own_picture());
        });
        assert!(window.has_own_picture(), "the cover never became ready");
        assert_eq!(
            window.pixel(),
            RED,
            "the overlay has uncovered the picture area"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_in_a_hidden_folder_is_covered_during_youtube_resolution() {
    use okp_core::url_resolver::UrlResolverMode;

    on_gtk_thread(|| {
        let window = Window::new(true);
        fs::create_dir(window.root.path().join(".hidden")).unwrap();
        let film = window.film(".hidden/film.mkv");
        let executable = window.root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &executable,
            "#!/bin/sh\nsleep 2\nprintf '%s\\n' '{\"url\":\"http://127.0.0.1:9/video.mp4\"}'\n",
        );
        window
            .state
            .borrow_mut()
            .url_resolver
            .configure(
                UrlResolverMode::Executable,
                Some(executable.to_string_lossy().into_owned()),
                Some(5000),
            )
            .unwrap();
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the hidden film", |window| {
            window.plays(&film) && window.pixel() == RED
        });

        crate::playlist_ops::load_media_url(
            &window.state,
            "https://www.youtube.com/watch?v=fixture1920".to_owned(),
        );
        assert!(window.state.borrow().url_resolver.is_resolving());
        window.next_frame();
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_next_film_is_black_until_its_first_picture() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        let (film, next) = (window.film("film.mkv"), window.film("next.mkv"));
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        window.open(&next);
        window.next_frame();
        // The engine may be quick. Then it is the picture of the next one already.
        let shown = window.pixel();
        assert!(shown == BLACK || window.has_own_picture());
        window.until("the picture of the next one", |window| {
            window.pixel() == RED
        });
        let state = window.state.borrow();
        let entry = state.current_engine_entry;
        assert!(state.mpv.as_ref().unwrap().shows_picture_since(entry));
        assert_eq!(state.current_file.as_deref(), Some(&*next));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_is_closed_leaves_no_picture() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        let film = window.film("film.mkv");
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        assert!(crate::playback::close_current_media(
            &window.state,
            &window.toast
        ));
        window.next_frame();
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
    });
}

/// A repeat, a retry, the way back after the end: black would only flash.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_opens_again_right_after_itself_keeps_its_picture() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        let film = window.film("film.mkv");
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.pixel() == RED
        });
        for _ in 0..5 {
            window.open(&film);
            assert_eq!(window.pixel(), RED); // at once: the film is back within a few frames
            window.for_a_while(|window| assert_eq!(window.pixel(), RED));
        }
        // What a private session has shown is not kept after it, and the other way round.
        crate::playback::set_private_session(&mut window.state.borrow_mut(), true);
        window.open(&film);
        assert_eq!(window.pixel(), BLACK);
    });
}

/// What the two tests above are worth: without the cover the picture is there.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_picture_would_be_seen_without_the_cover() {
    on_gtk_thread(|| {
        let window = Window::new(false);
        window.until("the window", |window| window.layers.width() > 0);
        window.until("the picture", |window| window.pixel() == RED);
        window.open(&window.song());
        assert_eq!(window.pixel(), RED);
    });
}
