//! #1583: History changes in place while a video plays. The position of the playing video is
//! saved every few seconds, and every save refreshes the page, as a list and in Covers.

use super::*;

/// How a view of History names its items and what it says about them.
#[derive(Clone, Copy, Debug)]
struct View {
    tab: &'static str,
    item: &'static str,
    title: &'static str,
    state: &'static str,
    progress: &'static str,
}

const LIST: View = View {
    tab: "List",
    item: "okp-history-row",
    title: "okp-history-row-title",
    state: "okp-history-progress-label",
    progress: "okp-media-thumb-progress",
};
const COVERS: View = View {
    tab: "Covers",
    item: "okp-home-card",
    title: "okp-recent-title",
    state: "okp-recent-time-left",
    progress: "okp-recent-progress",
};

/// The History page in a window too low for all of it. Files are `(name, position out of
/// 3600 seconds, minute)`; the highest minute was saved last.
struct HistoryOnScreen {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    surface: EmptySurface,
    root: tempfile::TempDir,
    revision: Cell<u32>,
    view: View,
}

impl HistoryOnScreen {
    fn open(view: View, files: &[(&str, f64, i64)]) -> Self {
        let root = tempfile::tempdir().expect("temporary history directory");
        let state = Rc::new(RefCell::new(PlayerState {
            history: history_of(root.path(), "first", files),
            ..PlayerState::default()
        }));
        let toast = Rc::new(StatusToast::new());
        let window = gtk::ApplicationWindow::builder()
            .default_width(900)
            .default_height(400)
            .build();
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast));
        settle_main_loop(40);
        let page = Self {
            window,
            state,
            toast,
            surface,
            root,
            revision: Cell::new(0),
            view,
        };
        page.click("okp-view-tab", view.tab);
        page
    }

    /// The history holds `files` now, and the next engine poll refreshes the page.
    fn save(&self, files: &[(&str, f64, i64)]) {
        self.revision.set(self.revision.get() + 1);
        let revision = format!("save-{}", self.revision.get());
        self.state.borrow_mut().history = history_of(self.root.path(), &revision, files);
        self.surface.mark_stale();
        self.surface
            .refresh_when_stale(&self.window, &self.state, Rc::clone(&self.toast));
        settle_main_loop(10);
    }

    fn with_class(&self, class: &str) -> Vec<gtk::Widget> {
        descendants_with_class(self.surface.history_host.upcast_ref(), class)
    }

    fn click(&self, class: &str, label: &str) {
        self.with_class(class)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no {label}"))
            .emit_clicked();
        settle_main_loop(20);
    }

    fn search(&self, text: &str) {
        self.with_class("okp-history-search")[0]
            .downcast_ref::<gtk::Editable>()
            .expect("the search is an entry")
            .set_text(text);
        settle_main_loop(40);
    }

    /// The titles and their buttons in the order they have on screen.
    fn items(&self) -> Vec<(String, gtk::Widget)> {
        let mut items = self.with_class(self.view.item);
        items.sort_by_key(|item| {
            let bounds = item
                .compute_bounds(&self.window)
                .expect("the item is shown");
            (bounds.y().round() as i32, bounds.x().round() as i32)
        });
        items
            .into_iter()
            .map(|item| {
                let title = label_text_with_class(&item, self.view.title).expect("a title");
                (title, item)
            })
            .collect()
    }

    fn titles(&self) -> Vec<String> {
        self.items().into_iter().map(|(title, _)| title).collect()
    }

    fn item(&self, title: &str) -> gtk::Widget {
        self.items()
            .into_iter()
            .find(|(name, _)| name == title)
            .unwrap_or_else(|| panic!("{title} is not shown"))
            .1
    }

    fn label(&self, class: &str) -> Vec<String> {
        self.with_class(class)
            .iter()
            .filter_map(|label| label.downcast_ref::<gtk::Label>())
            .map(|label| label.text().to_string())
            .collect()
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::RootExt::focus(&self.window)
    }

    fn scroll(&self) -> gtk::Adjustment {
        self.surface
            .history_host
            .first_child()
            .and_downcast::<gtk::ScrolledWindow>()
            .expect("the page scrolls")
            .vadjustment()
    }

    fn progress(&self, item: &gtk::Widget) -> f64 {
        descendants_with_class(item, self.view.progress)[0]
            .downcast_ref::<gtk::ProgressBar>()
            .expect("a progress bar")
            .fraction()
    }
}

const NAMES: [&str; 12] = [
    "Film 00", "Film 01", "Film 02", "Film 03", "Film 04", "Film 05", "Film 06", "Film 07",
    "Film 08", "Film 09", "Film 10", "Film 11",
];

/// Twelve films; the first one plays and is at `position`.
fn films(position: f64, minute: i64) -> Vec<(&'static str, f64, i64)> {
    let mut films: Vec<_> = NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| (*name, 900.0, 100 - index as i64))
        .collect();
    films[0] = (NAMES[0], position, minute);
    films
}

fn everything_stays_through_several_saves(view: View) {
    on_gtk_thread(move || {
        let _css = AppStylesheet::install();
        let page = HistoryOnScreen::open(view, &films(600.0, 100));
        let playing = page.item("Film 00");
        assert!(playing.grab_focus());
        settle_main_loop(5);
        page.scroll().set_value(30.0);
        settle_main_loop(5);
        assert_eq!(page.scroll().value(), 30.0, "the page is higher than it");
        let items = page.items();
        assert_eq!(items.len(), 12);
        let titles = page.with_class(view.title);

        for save in 1..=4 {
            let state = label_text_with_class(&playing, view.state);
            let progress = page.progress(&page.item("Film 00"));
            page.save(&films(
                600.0 + 300.0 * f64::from(save),
                100 + i64::from(save),
            ));
            assert_eq!(page.focus().as_ref(), Some(&playing), "focus, save {save}");
            assert_eq!(page.items(), items, "save {save} replaced an item");
            assert_eq!(
                page.with_class(view.title),
                titles,
                "save {save} replaced what is under the pointer"
            );
            assert_eq!(page.scroll().value(), 30.0, "save {save} scrolled");
            assert_ne!(label_text_with_class(&playing, view.state), state);
            assert!(page.progress(&playing) > progress);
        }
        page.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_history_list_keeps_its_focus_rows_and_place_through_saves() {
    everything_stays_through_several_saves(LIST);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_history_covers_keep_their_focus_cards_and_place_through_saves() {
    everything_stays_through_several_saves(COVERS);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_open_history_menu_stays_open_through_saves() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let page = HistoryOnScreen::open(LIST, &films(600.0, 100));
        let menu_of = |title: &str| {
            let row = page.item(title).parent().expect("the row has its actions");
            find_descendant::<gtk::MenuButton>(&row).expect("row actions")
        };
        for name in ["Film 00", "Film 02"] {
            let menu = menu_of(name);
            menu.popup();
            settle_main_loop(10);
            let popover = menu.popover().expect("the menu opened");
            assert!(popover.is_visible());
            page.save(&films(1200.0, 101));
            page.save(&films(1500.0, 102));
            assert_eq!(menu_of(name), menu);
            assert_eq!(menu.popover().as_ref(), Some(&popover));
            assert!(popover.is_visible(), "the menu of {name} closed");
            // Another window of the player saves this film: it moves to the top.
            let mut moved = films(1500.0, 102);
            let at = moved.iter().position(|film| film.0 == name).unwrap();
            moved[at] = (name, 1800.0, 200);
            page.save(&moved);
            assert_eq!(page.titles()[0], name);
            assert!(popover.is_visible(), "the menu of {name} closed on a move");
            menu.popdown();
            page.save(&films(600.0, 100));
        }
        page.window.destroy();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_history_item_that_moves_appears_or_leaves_is_in_its_place_at_once() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        for view in [LIST, COVERS] {
            for narrowed in ["", "filter", "search"] {
                let page = HistoryOnScreen::open(
                    view,
                    &[
                        ("Film A", 900.0, 4),
                        ("Film B", 900.0, 3),
                        ("Film C", 900.0, 2),
                        ("Film D", 900.0, 1),
                    ],
                );
                match narrowed {
                    "filter" => page.click("okp-history-filter-chip", "Videos"),
                    "search" => page.search("film"),
                    _ => {}
                }
                assert_eq!(page.titles(), ["Film A", "Film B", "Film C", "Film D"]);
                let moving = page.item("Film C");
                let staying = [page.item("Film B"), page.item("Film D")];
                assert!(moving.grab_focus());

                page.save(&[
                    ("Film C", 1800.0, 6),
                    ("Film N", 900.0, 5),
                    ("Film B", 900.0, 3),
                    ("Film D", 900.0, 1),
                    ("Film E", 900.0, 0),
                ]);
                let what = format!("{} {narrowed}", view.tab);
                assert_eq!(
                    page.titles(),
                    ["Film C", "Film N", "Film B", "Film D", "Film E"],
                    "{what}"
                );
                assert_eq!(page.item("Film C"), moving, "{what}");
                assert_eq!(page.focus().as_ref(), Some(&moving), "{what}");
                assert_eq!([page.item("Film B"), page.item("Film D")], staying);
                if !narrowed.is_empty() {
                    assert_eq!(page.label("okp-history-result-caption"), ["5 results"]);
                }

                // What a filter or a search leaves out does not appear.
                if narrowed == "search" {
                    page.save(&[("Other", 900.0, 7), ("Film D", 900.0, 1)]);
                    assert_eq!(page.titles(), ["Film D"]);
                    assert_eq!(page.item("Film D"), staying[1]);
                    page.save(&[("Other", 900.0, 7)]);
                    assert!(page.titles().is_empty());
                    page.save(&[("Film A", 900.0, 8), ("Other", 900.0, 7)]);
                    assert_eq!(page.titles(), ["Film A"]);
                }
                page.window.destroy();
            }
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_old_history_item_that_plays_again_moves_to_today_with_its_focus() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        // The minute of `history_of` that is now.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64;
        let today = (now - 1_700_000_000) / 60;
        for view in [LIST, COVERS] {
            let old = [
                ("Film A", 900.0, 3),
                ("Film B", 900.0, 2),
                ("Film C", 900.0, 1),
            ];
            let page = HistoryOnScreen::open(view, &old);
            assert_eq!(page.label("okp-history-bucket").len(), 1);
            let playing = page.item("Film B");
            let staying = [page.item("Film A"), page.item("Film C")];
            assert!(playing.grab_focus());

            page.save(&[("Film B", 1200.0, today), old[0], old[2]]);
            assert_eq!(page.label("okp-history-bucket").len(), 2, "{view:?}");
            assert_eq!(page.titles(), ["Film B", "Film A", "Film C"]);
            assert_eq!(page.item("Film B"), playing, "{view:?}");
            assert_eq!(page.focus().as_ref(), Some(&playing), "{view:?}");
            assert_eq!([page.item("Film A"), page.item("Film C")], staying);

            // Its new group goes with it when it is removed.
            page.save(&[old[0], old[2]]);
            assert_eq!(page.label("okp-history-bucket").len(), 1);
            assert_eq!(page.titles(), ["Film A", "Film C"]);
            assert_eq!([page.item("Film A"), page.item("Film C")], staying);
            page.window.destroy();
        }
    });
}
