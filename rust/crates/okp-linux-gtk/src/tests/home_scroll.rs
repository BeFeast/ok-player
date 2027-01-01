//! #1531: Home stays where it was scrolled while a video plays. The position of the playing
//! video is saved every few seconds, and every save refreshes Home.

use super::*;

/// Home over a playing video, in a window too low for the whole page.
struct PlayingHome {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    surface: EmptySurface,
    root: tempfile::TempDir,
}

impl PlayingHome {
    /// `films` are the names in the history, the newest first, with how far each was watched
    /// out of 3600 seconds. The first one plays.
    fn open(films: &[(&str, f64)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut document = okp_core::history::History::default();
        for (age, (name, position)) in films.iter().enumerate() {
            let path = root.path().join(name);
            fs::write(&path, b"media").unwrap();
            document.files.insert(
                path.to_string_lossy().into_owned(),
                okp_core::history::FileEntry {
                    position: *position,
                    duration: 3600.0,
                    finished: *position >= FINISHED,
                    updated_at_unix: 1_700_000_000 - age as i64 * 60,
                    ..Default::default()
                },
            );
        }
        let history = root.path().join("history.json");
        fs::write(&history, serde_json::to_vec(&document).unwrap()).unwrap();
        let history = history::HistoryStore::open_test(history);
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            history,
            ..PlayerState::default()
        }));
        state.borrow_mut().current_file = films.first().map(|(name, _)| root.path().join(name));
        let window = gtk::ApplicationWindow::builder()
            .default_width(1000)
            .default_height(420)
            .build();
        let toast = Rc::new(StatusToast::new());
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        surface.set_has_media(true);
        window.present();
        let home = Self {
            window,
            state,
            toast,
            surface,
            root,
        };
        home.go_home();
        home
    }

    fn go_home(&self) {
        self.surface.open_browse(
            IdlePage::Welcome,
            &self.window,
            Rc::clone(&self.state),
            Rc::clone(&self.toast),
        );
        settle_main_loop(40);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn save_position(&self, name: &str, position: f64) {
        let mut state = self.state.borrow_mut();
        state.history.record_source_with_title(
            &PlaylistItem::Local(self.path(name)),
            position,
            3600.0,
            false,
            false,
            okp_core::nfo_metadata::HistoryTitleUpdate::Preserve,
        );
        state.history.save();
    }

    /// The part of an engine poll that refreshes Home.
    fn poll(&self) {
        if history::report_history_events(self.state.borrow_mut().history.poll_events()) {
            self.surface.mark_stale();
        }
        self.surface
            .refresh_when_stale(&self.window, &self.state, Rc::clone(&self.toast));
        settle_main_loop(8);
    }

    /// Another window of the player saves `position`, and Home shows it.
    fn save_elsewhere(&self, name: &str, position: f64) {
        self.save_position(name, position);
        let started = Instant::now();
        while self.listed_position(name) != position {
            assert!(started.elapsed() < Duration::from_secs(5), "no refresh");
            self.poll();
        }
        // A focus that was lost moves on in a later frame.
        settle_main_loop(20);
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::RootExt::focus(&self.window)
    }

    fn listed_position(&self, name: &str) -> f64 {
        let path = self.path(name).to_string_lossy().into_owned();
        match self.surface.model.borrow().as_ref() {
            Some(okp_core::recents_shelf::WelcomeShelf::Items(items)) => {
                items
                    .iter()
                    .find(|item| item.path == path)
                    .unwrap()
                    .position
            }
            other => panic!("Home lists the history: {other:?}"),
        }
    }

    fn scroll(&self) -> gtk::Adjustment {
        self.surface
            .welcome_host
            .first_child()
            .and_downcast::<gtk::ScrolledWindow>()
            .expect("Home scrolls")
            .vadjustment()
    }

    fn card(&self, class: &str, name: &str) -> gtk::Widget {
        let key = self.path(name).to_string_lossy().into_owned();
        let path = okp_core::playlist::history_key_display(&key);
        descendants_with_class(self.surface.welcome_host.upcast_ref(), class)
            .into_iter()
            .find(|card| card.tooltip_text().as_deref() == Some(&*path))
            .unwrap_or_else(|| panic!("no {class} for {name}"))
    }

    fn top_in_window(&self, widget: &gtk::Widget) -> f32 {
        widget.compute_bounds(&self.window).unwrap().y()
    }
}

const FINISHED: f64 = 3590.0;

fn half_watched_history() -> Vec<(&'static str, f64)> {
    vec![
        ("Playing.mkv", 600.0),
        ("Second.mkv", 700.0),
        ("Third.mkv", 800.0),
        ("Done A.mkv", FINISHED),
        ("Done B.mkv", FINISHED),
        ("Done C.mkv", FINISHED),
        ("Done D.mkv", FINISHED),
    ]
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn home_keeps_its_place_and_focus_through_a_minute_of_saved_positions() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        let tile = home.card("okp-recent-tile", "Done B.mkv");
        assert!(tile.grab_focus());
        settle_main_loop(5);
        let scroll = home.scroll();
        let place = (scroll.upper() - scroll.page_size()) - 20.0;
        assert!(place > 100.0, "Home is higher than the window");
        scroll.set_value(place);
        settle_main_loop(5);
        let top = home.top_in_window(&tile);

        // One save every five seconds of a minute.
        for save in 1..=12 {
            home.save_position("Playing.mkv", 600.0 + 5.0 * f64::from(save));
            let started = Instant::now();
            while home.listed_position("Playing.mkv") != 600.0 + 5.0 * f64::from(save) {
                assert!(started.elapsed() < Duration::from_secs(5), "no refresh");
                home.poll();
            }
            assert_eq!(home.scroll().value(), place, "save {save} moved Home");
            assert_eq!(home.top_in_window(&tile), top, "save {save}");
            assert_eq!(
                gtk::prelude::RootExt::focus(&home.window).as_ref(),
                Some(&tile),
                "save {save} took the focus"
            );
        }
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_shelf_that_appears_above_leaves_the_rows_on_screen_in_place() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        // Nothing to continue but the playing film, so Home has no Continue shelf.
        let mut films = half_watched_history();
        for (_, position) in &mut films[1..] {
            *position = FINISHED;
        }
        let home = PlayingHome::open(&films);
        let tile = home.card("okp-recent-tile", "Done D.mkv");
        assert!(tile.grab_focus());
        settle_main_loop(5);
        let scroll = home.scroll();
        scroll.set_value(scroll.upper() - scroll.page_size());
        settle_main_loop(5);
        let (place, top) = (home.scroll().value(), home.top_in_window(&tile));
        assert!(place > 50.0, "Home is higher than the window");

        // The next film starts: the first one leaves the lead for the Continue shelf.
        home.state.borrow_mut().current_file = Some(home.path("Second.mkv"));
        home.surface.mark_stale();
        home.poll();
        settle_main_loop(20);
        home.card("okp-continue-card", "Playing.mkv");

        assert!(
            home.scroll().value() > place + 100.0,
            "the new shelf took room above"
        );
        assert!(
            (home.top_in_window(&tile) - top).abs() <= 1.0,
            "the row moved from {top} to {}",
            home.top_in_window(&tile)
        );
        assert_eq!(
            gtk::prelude::RootExt::focus(&home.window).as_ref(),
            Some(&tile)
        );
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_changed_item_shows_its_new_state_on_the_same_button() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        home.scroll().set_value(120.0);
        let card = home.card("okp-continue-card", "Second.mkv");
        assert!(card.grab_focus());
        settle_main_loop(5);
        let meta = || label_text_with_class(&card, "okp-continue-card-meta").unwrap();
        let before = meta();
        // Saved by another window of the player: newest now, further along.
        home.save_position("Second.mkv", 2400.0);
        let started = Instant::now();
        while home.listed_position("Second.mkv") != 2400.0 {
            assert!(started.elapsed() < Duration::from_secs(5), "no refresh");
            home.poll();
        }
        assert_ne!(meta(), before, "the time left follows the save");
        assert_eq!(home.card("okp-continue-card", "Second.mkv"), card);
        assert_eq!(
            gtk::prelude::RootExt::focus(&home.window).as_ref(),
            Some(&card)
        );
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_focused_item_keeps_the_focus_when_it_changes_places() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        let third = home.card("okp-continue-card", "Third.mkv");
        assert!(third.grab_focus());
        settle_main_loop(5);
        home.save_elsewhere("Third.mkv", 2400.0);
        assert_eq!(home.card("okp-continue-card", "Third.mkv"), third);
        assert_eq!(home.focus(), Some(third), "first on its shelf now");
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_focus_goes_with_an_item_to_the_other_shelf() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        let finished = home.card("okp-recent-tile", "Done B.mkv");
        assert!(finished.grab_focus());
        settle_main_loop(5);
        home.save_elsewhere("Done B.mkv", 900.0);
        let started_over = home.card("okp-continue-card", "Done B.mkv");
        assert_eq!(home.focus(), Some(started_over));
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_focus_stays_on_the_lead_when_the_next_film_starts() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        let lead = || {
            let leads = descendants_with_class(home.surface.welcome_host.upcast_ref(), "okp-lead");
            assert_eq!(leads.len(), 1);
            leads[0].clone()
        };
        let first = lead();
        assert!(first.child_focus(gtk::DirectionType::TabForward));
        settle_main_loop(5);
        assert!(home.focus().is_some_and(|focus| focus.is_ancestor(&first)));

        home.state.borrow_mut().current_file = Some(home.path("Second.mkv"));
        home.surface.mark_stale();
        home.poll();
        settle_main_loop(20);

        let next = lead();
        assert_ne!(next, first);
        assert!(home.focus().is_some_and(|focus| focus.is_ancestor(&next)));
        home.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn coming_back_to_home_from_the_video_starts_at_its_top() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let home = PlayingHome::open(&half_watched_history());
        home.scroll().set_value(120.0);
        settle_main_loop(5);
        assert_eq!(home.scroll().value(), 120.0);
        home.surface.close_browse();
        settle_main_loop(40);
        home.save_position("Playing.mkv", 900.0);
        settle_main_loop(20);
        home.state.borrow_mut().history.poll_events();
        home.go_home();
        assert_eq!(home.listed_position("Playing.mkv"), 900.0);
        assert_eq!(home.scroll().value(), 0.0);
        home.window.destroy();
    });
}

fn library_film(id: &str, continues: bool) -> crate::jellyfin_view::HomeMovieItem {
    crate::jellyfin_view::HomeMovieItem {
        id: id.to_owned(),
        title: id.to_owned(),
        year: None,
        episode: None,
        duration: Some(3600.0),
        position: continues.then_some(600.0),
        cover: None,
        backdrop: false,
        continues,
        recent_kind: None,
    }
}

fn new_episode(id: &str) -> crate::jellyfin_view::HomeMovieItem {
    crate::jellyfin_view::HomeMovieItem {
        recent_kind: Some(crate::jellyfin_view::HomeRecentKind::Episode),
        ..library_film(id, false)
    }
}

/// The names of the shelves on screen, and the cards of the library in each of them.
fn shelves(home: &PlayingHome) -> Vec<String> {
    descendants_with_class(
        home.surface.welcome_host.upcast_ref(),
        "okp-home-section-title",
    )
    .into_iter()
    .filter(gtk::Widget::is_mapped)
    .filter_map(|title| Some(title.downcast::<gtk::Label>().ok()?.text().to_string()))
    .collect()
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn home_names_each_shelf_once_and_shows_no_empty_one() {
    on_gtk_thread(|| {
        let home = PlayingHome::open(&half_watched_history());
        let ways = || {
            descendants_with_class(
                home.surface.welcome_host.upcast_ref(),
                "okp-home-section-link",
            )
            .into_iter()
            .filter(|way| way.is_mapped())
            .filter_map(|way| way.downcast::<gtk::Button>().ok()?.label())
            .filter(|label| label == "Library")
            .count()
        };
        let show = |films: &[crate::jellyfin_view::HomeMovieItem]| {
            home.surface
                .set_home_movies(films.to_vec(), Default::default());
            settle_main_loop(20);
            shelves(&home)
        };
        let own = show(&[]);
        assert!(!own.is_empty());
        for title in ["Continue from Jellyfin", "Recently added", "New episodes"] {
            assert!(!own.iter().any(|shown| shown == title), "{own:?}");
        }
        let with = |titles: &[&str]| {
            let mut all: Vec<_> = own.clone();
            all.extend(titles.iter().map(|title| (*title).to_owned()));
            all.sort();
            all
        };
        let (begun, added) = (library_film("a", true), library_film("b", false));
        let episode = new_episode("c");
        for (films, titles) in [
            (vec![begun.clone()], vec!["Continue from Jellyfin"]),
            (vec![added.clone()], vec!["Recently added"]),
            (vec![episode.clone()], vec!["New episodes"]),
            (
                vec![begun.clone(), episode.clone()],
                vec!["Continue from Jellyfin", "New episodes"],
            ),
            (
                vec![added.clone(), episode.clone()],
                vec!["Recently added", "New episodes"],
            ),
            (
                vec![begun.clone(), added.clone()],
                vec!["Continue from Jellyfin", "Recently added"],
            ),
            (
                vec![begun, added, episode],
                vec!["Continue from Jellyfin", "Recently added", "New episodes"],
            ),
        ] {
            let mut shown = show(&films);
            shown.sort();
            assert_eq!(shown, with(&titles));
            let names: std::collections::HashSet<_> = shown.iter().collect();
            assert_eq!(
                names.len(),
                shown.len(),
                "two shelves with one name: {shown:?}"
            );
            assert_eq!(ways(), 1, "one way to the library");
        }
    });
}
