use super::*;
use crate::tests::on_gtk_thread;

const LIMIT: Duration = Duration::from_secs(60);
const RED: [u8; 3] = [255, 0, 0];
const BLACK: [u8; 3] = [0, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
/// The size of the picture of a card.
const CARD: (i32, i32) = (320, 180);

/// A window whose video area has the last picture of the engine, a red one, and the cover over it.
pub(crate) struct Window {
    window: gtk::Window,
    layers: gtk::Overlay,
    pub(crate) state: Rc<RefCell<PlayerState>>,
    toast: StatusToast,
    root: tempfile::TempDir,
}

impl Window {
    pub(crate) fn new(covered: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut mpv = Mpv::new_headless_with_options(&[("ao".to_owned(), "null".to_owned())])
            .expect("libmpv is required");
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
    pub(crate) fn film(&self, name: &str) -> PathBuf {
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

    pub(crate) fn open(&self, path: &Path) {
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
    pub(crate) fn next_frame(&self) {
        let clock = self.layers.frame_clock().expect("a window on the screen");
        let now = clock.frame_counter();
        self.until("the next frame", |window| {
            window.layers.queue_draw(); // a window that stands still has no next one
            clock.frame_counter() > now + 1
        });
    }

    pub(crate) fn turn(&self) {
        crate::playlist_ops::poll_url_resolution(&self.state);
        crate::track_popovers::drain_mpv_events(&self.state, &self.toast);
        if let Some(cover) = self.state.borrow().picture_cover.clone() {
            cover.follow(&self.state.borrow());
        }
        if !glib::MainContext::default().iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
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

    pub(crate) fn has_own_picture(&self) -> bool {
        has_own_picture(&self.state.borrow())
    }

    /// yt-dlp as the player knows it. It answers for any page once [`Self::answer`] is called, and
    /// the film it names is served from here.
    pub(crate) fn pages(&self) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let mut film = b"YUV4MPEG2 W64 H36 F5:1 Ip A1:1 C420jpeg\n".to_vec();
            for _ in 0..300 {
                film.extend_from_slice(b"FRAME\n");
                film.extend(std::iter::repeat_n(128, 64 * 36 * 3 / 2));
            }
            for socket in server.incoming() {
                let Ok(mut socket) = socket else { return };
                let lines = std::io::BufReader::new(&socket).lines();
                let head = lines.map_while(Result::ok);
                assert_ne!(head.take_while(|line| !line.is_empty()).count(), 0);
                // The engine may close the connection when it has seen enough.
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: video/x-raw-yuv\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    film.len()
                );
                let _ = socket.write_all(&film);
            }
        });
        let answer = self.root.path().join("answer");
        let json =
            format!(r#"{{"title":"Episode","duration":60,"url":"http://{address}/film.y4m"}}"#);
        let script = format!(
            "#!/bin/sh\nwhile [ ! -f '{}' ]; do sleep 0.02; done\nprintf '%s\\n' '{json}'\n",
            answer.display()
        );
        let program = self.root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&program, script);
        let mut state = self.state.borrow_mut();
        let path = Some(program.to_string_lossy().into_owned());
        let mode = okp_core::url_resolver::UrlResolverMode::Executable;
        let resolver = &mut state.url_resolver;
        resolver.configure(mode, path, Some(60_000)).unwrap();
    }

    pub(crate) fn answer(&self) {
        fs::write(self.root.path().join("answer"), "").unwrap();
    }

    /// Whether the viewer sees the thumbnail: [`green`], or a JPEG of it.
    pub(crate) fn shows_green(&self) -> bool {
        let [red, green, blue] = self.pixel();
        red < 40 && green > 215 && blue < 40
    }

    pub(crate) fn shows_film(&self) -> bool {
        self.pixel() == RED
    }

    pub(crate) fn plays(&self, path: &Path) -> bool {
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

/// The picture of a card.
pub(crate) fn green() -> gdk::Texture {
    let (width, height) = CARD;
    let bytes = GREEN.repeat((width * height) as usize);
    let format = gdk::MemoryFormat::R8g8b8;
    let bytes = glib::Bytes::from_owned(bytes);
    gdk::MemoryTexture::new(width, height, format, &bytes, width as usize * 3).upcast()
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_page_shows_its_saved_thumbnail_while_it_loads_and_not_that_of_another() {
    on_gtk_thread(|| {
        let window = Window::new(true);
        window.pages();
        let [known, unknown] = ["known000001", "unknown0001"]
            .map(|id| format!("https://www.youtube.com/watch?v={id}"));
        let thumbnail = window.root.path().join("thumbnail.jpg");
        image::RgbImage::from_pixel(640, 360, image::Rgb(GREEN))
            .save(&thumbnail)
            .unwrap();
        let cache = window.root.path().join("cache");
        let thumbnail = fs::read(thumbnail).unwrap();
        okp_core::url_poster::store_url_poster(&thumbnail, &cache, &known).unwrap();
        let saved = cache.join(okp_core::url_poster::URL_POSTER_DIR);
        let mut state = window.state.borrow_mut();
        state.picture_cover.as_mut().unwrap().saved = Some(saved);
        drop(state);

        let film = window.film("film.mkv");
        window.until("the window", |window| window.layers.width() > 0);
        window.open(&film);
        window.until("the picture of the film", |window| {
            window.plays(&film) && window.shows_film()
        });
        let open = |page: &String| {
            crate::playlist_ops::load_media_url(&window.state, page.clone());
            window.next_frame();
            assert!(!window.shows_film(), "the film before");
        };
        open(&known);
        window.until("its thumbnail", Window::shows_green);
        open(&unknown);
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
        // The thumbnail is still being read when the next page opens.
        crate::playlist_ops::load_media_url(&window.state, known.clone());
        open(&unknown);
        window.for_a_while(|window| assert_eq!(window.pixel(), BLACK));
        open(&known);
        window.until("its thumbnail again", Window::shows_green);
        window.answer();
        window.until("its first picture", |window| {
            assert!(window.shows_green() || window.has_own_picture());
            window.shows_film()
        });
    });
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
