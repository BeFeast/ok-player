//! #1782: the numbers of "Stats for nerds" follow playback, as long as somebody looks at them.

use super::*;
use crate::tests::{descendants_with_class, settle_main_loop, test_application};

struct Window {
    window: gtk::Window,
    parent: gtk::ApplicationWindow,
}

impl Window {
    /// The window as the I key opens it.
    fn of(player: &Player) -> Self {
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        parent.present();
        open_media_info_window(&parent, &player.state, Rc::new(StatusToast::new()));
        let kind = CompanionWindowKind::MediaInfo;
        let window = existing_companion_window(&player.state, kind).expect("it opens");
        Self { window, parent }
    }

    fn all(&self, class: &str) -> Vec<gtk::Widget> {
        descendants_with_class(self.window.upcast_ref(), class)
    }

    fn press(&self, class: &str, label: &str) {
        let buttons = self.all(class).into_iter();
        let mut buttons = buttons.filter_map(|it| it.downcast::<gtk::Button>().ok());
        let button = buttons.find(|it| {
            let own = it.label().is_some_and(|text| text == label);
            own || class == "okp-media-info-copy"
        });
        button.expect(label).emit_clicked();
    }

    fn tab(&self, label: &str) {
        self.press("okp-media-info-tab", label);
    }

    fn row(&self, name: &str) -> Option<String> {
        let text = |widget: Option<gtk::Widget>| {
            widget
                .and_downcast::<gtk::Label>()
                .map(|it| it.text().to_string())
        };
        let rows = self.all("okp-info-row").into_iter();
        let rows = rows.filter(|row| text(row.first_child()).as_deref() == Some(name));
        // About, which comes first, is of the page and not of the stream.
        text(rows.last()?.last_child())
    }

    fn position(&self) -> f64 {
        let text = self.row("Position").unwrap_or_default();
        text.trim_end_matches(" s").parse().unwrap_or(-1.0)
    }

    fn is_stopped(&self) -> bool {
        self.all("okp-media-info-stopped")[0].is_visible()
    }

    fn path(&self) -> gtk::Label {
        self.all("okp-media-info-path")[0]
            .clone()
            .downcast()
            .unwrap()
    }

    /// What Copy all puts on the clipboard.
    fn copied(&self) -> String {
        let clipboard = WidgetExt::display(&self.window).clipboard();
        clipboard.set_text("nothing");
        self.press("okp-media-info-copy", "Copy all");
        let read = || {
            let text = Rc::new(RefCell::new(None));
            let into = Rc::clone(&text);
            clipboard.read_text_async(gtk::gio::Cancellable::NONE, move |read| {
                *into.borrow_mut() = Some(read.unwrap().unwrap().to_string());
            });
            until("the clipboard answers", || text.borrow().is_some());
            text.take().unwrap()
        };
        until("it is copied", || read() != "nothing");
        read()
    }

    fn close(self) {
        self.window.close();
        self.parent.destroy();
        settle_main_loop(5);
    }
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        if !glib::MainContext::default().iteration(false) {
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn wait(time: Duration) {
    let since = Instant::now();
    until("a while", || since.elapsed() > time);
}

fn copied_position(text: &str) -> f64 {
    let mut lines = text.lines();
    let line = lines.find(|line| line.trim_start().starts_with("Position"));
    let number = line
        .unwrap()
        .split_whitespace()
        .find_map(|it| it.parse().ok());
    number.unwrap()
}

/// The place in the last sample that the engine was asked for.
fn sampled(player: &Player) -> Option<String> {
    let info = player.mpv(Mpv::observed_media_info)?;
    let mut rows = info.sections.into_iter().flat_map(|section| section.rows);
    rows.find(|row| row.label == "Position")
        .map(|row| row.value)
}

const MORE_THAN_A_PAUSE: Duration = Duration::from_millis(1700);

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_numbers_follow_playback_while_somebody_looks() {
    on_gtk_thread(|| {
        let player = Player::new();
        player.queue(&[0, 1]);
        let window = Window::of(&player);
        // Another tab asks for nothing.
        window.tab("Streams");
        let before = sampled(&player);
        wait(MORE_THAN_A_PAUSE);
        assert_eq!(sampled(&player), before);
        window.tab("Stats for nerds");
        until("it moves", || window.position() > 1.5);
        let first = window.position();
        until("it moves on", || window.position() > first);

        // What is selected in the window stays so.
        let path = window.path();
        path.select_region(1, 6);
        player.mpv(|mpv| mpv.seek_absolute(30.0)).unwrap();
        until("the jump is seen", || window.position() > 29.0);
        assert_eq!(path.selection_bounds(), Some((1, 6)));

        player.mpv(|mpv| mpv.set_paused(true)).unwrap();
        wait(MORE_THAN_A_PAUSE);
        let paused = window.position();
        wait(MORE_THAN_A_PAUSE);
        assert_eq!(window.position(), paused, "it is paused");
        assert!(!window.is_stopped());

        // Copy all has the numbers of now, also from another tab.
        window.tab("Streams");
        player.mpv(|mpv| mpv.seek_absolute(40.0)).unwrap();
        player.until("the engine jumps", || {
            let place = player.mpv(Mpv::observed_playback_state).time_pos;
            place.is_some_and(|at| at > 39.0)
        });
        let copied = window.copied();
        assert!(copied_position(&copied) > 39.0, "{copied}");
        assert!(copied.contains("episode-1"), "{copied}");
        window.tab("Stats for nerds");

        // Another file is open: the numbers are not its own, and the window says so.
        until("the last look", || window.position() > 39.0);
        player.mpv(|mpv| mpv.set_paused(false)).unwrap();
        player.next(1);
        until("the window tells", || window.is_stopped());
        let last = window.position();
        assert!(last > 39.0, "{last}");
        wait(MORE_THAN_A_PAUSE);
        assert_eq!(window.position(), last);
        let copied = window.copied();
        assert!(copied.contains("episode-1") && !copied.contains("episode-2"));
        assert!(copied_position(&copied) > 39.0, "{copied}");

        // The same one again.
        player.queue(&[0]);
        until("it goes on", || {
            !window.is_stopped() && (0.0..20.0).contains(&window.position())
        });

        // Nobody looks any more.
        window.close();
        wait(MORE_THAN_A_PAUSE);
        let before = sampled(&player);
        wait(MORE_THAN_A_PAUSE);
        assert_eq!(sampled(&player), before);
    });
}

/// The viewer changes the codec of a page, or a file is replaced on the disk. The window is still about
/// the same item, and tells of one stream only.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn another_stream_of_the_same_item_is_told_of_as_a_whole() {
    fn changes(player: &Player, change: impl Fn()) {
        let name = "Duration";
        for tab in ["Streams", "Stats for nerds"] {
            let window = Window::of(player);
            window.tab(tab);
            let row = || window.row(name);
            let (before, path) = (row().expect(name), window.path().text());
            let line = |value: &str| format!("{name}: {value}\n");
            assert!(window.copied().contains(&line(&before)));
            change();
            until("the streams are new", || {
                row().is_some_and(|it| it != before)
            });
            let copied = window.copied();
            assert!(copied.contains(&line(&row().unwrap())), "{copied}");
            assert!(!copied.contains(&line(&before)), "{copied}");
            assert!(!window.is_stopped());
            assert_eq!(window.path().text(), path);
            window.close();
        }
    }
    on_gtk_thread(|| {
        let player = Player::with_pages(false);
        player.open_page(PAGE);
        let on = Cell::new(false);
        changes(&player, || {
            on.set(!on.get());
            player.change_codec(if on.get() { "av1" } else { "h264" });
        });

        let player = Player::new();
        let (PlaylistItem::Local(film), PlaylistItem::Local(song)) =
            (&player.films[0], &player.song)
        else {
            unreachable!()
        };
        player.queue(&[0]);
        let length = Cell::new(60);
        changes(&player, || {
            length.set(length.get() - 10);
            let (sound, length) = (song.to_str().unwrap(), length.get());
            let track = format!("%{}%{sound},0,{length}\n", sound.len());
            fs::write(film, format!("# mpv EDL v0\n{track}")).unwrap();
            player.queue(&[0]);
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn no_window_opens_before_there_is_something_to_tell() {
    on_gtk_thread(|| {
        let player = Player::new();
        let PlaylistItem::Local(film) = &player.films[0] else {
            unreachable!()
        };
        player.state.borrow_mut().current_file = Some(film.clone());
        // As right after the load was asked for: the engine tells only of itself.
        player.mpv(|mpv| mpv.set_media_source(None));
        player.until("the engine tells", || {
            player.mpv(Mpv::observed_media_info).is_some()
        });
        let app = test_application();
        let parent = gtk::ApplicationWindow::builder().application(&app).build();
        parent.present();
        open_media_info_window(&parent, &player.state, Rc::new(StatusToast::new()));
        let kind = CompanionWindowKind::MediaInfo;
        assert!(existing_companion_window(&player.state, kind).is_none());
        parent.destroy();
        player.queue(&[0]);
        let window = Window::of(&player);
        assert!(window.row("Duration").is_some());
        window.close();
    });
}

/// The window tells no more of an address than it did when it was opened.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn new_numbers_bring_no_address_and_no_name() {
    on_gtk_thread(|| {
        let player = Player::new();
        player.queue(&[0]);
        {
            // The engine plays the file as the stream of this address.
            let state = &mut *player.state.borrow_mut();
            state.current_file = None;
            state.current_url = Some("https://example.org/film?token=secret".to_owned());
            state.resolved_url_title = Some("https://example.org/film?token=secret".to_owned());
        }
        player.private(true);
        let window = Window::of(&player);
        window.tab("Stats for nerds");
        until("it moves", || window.position() > 1.0);
        // The session ends, and a name becomes known.
        player.private(false);
        player.state.borrow_mut().resolved_url_title = Some("A secret film".to_owned());
        let before = window.position();
        until("it moves on", || window.position() > before);
        let copied = window.copied();
        for secret in ["secret", "example.org", "episode", "://"] {
            assert!(!copied.contains(secret), "{secret} in {copied}");
        }
        assert!(copied_position(&copied) >= before);
        window.close();
    });
}
