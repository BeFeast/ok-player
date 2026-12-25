//! Rows of widgets that stand side by side while there is room and wrap when there is not.

use super::*;

/// `widget` in a window that gives it exactly this width.
fn shown_at(widget: &impl IsA<gtk::Widget>, width: i32) -> gtk::Window {
    widget.set_size_request(width, 500);
    // The request holds a width the screen has no room for, the default one that is less than
    // the content would like.
    let window = gtk::Window::builder()
        .default_width(width)
        .child(widget)
        .build();
    window.present();
    settle_main_loop(30);
    assert_eq!(widget.width(), width);
    window
}

fn bounds(widget: &gtk::Widget, inside: &impl IsA<gtk::Widget>) -> (i32, i32, i32, i32) {
    let bounds = widget.compute_bounds(inside).expect("a widget on screen");
    (
        bounds.x().round() as i32,
        bounds.y().round() as i32,
        (bounds.x() + bounds.width()).round() as i32,
        (bounds.y() + bounds.height()).round() as i32,
    )
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_two_sources_of_library_share_a_row_that_has_room_and_can_all_be_reached() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        for (width, side_by_side) in [(440, false), (700, false), (800, true), (1900, true)] {
            let library = crate::jellyfin_view::LibrarySurface::new(Rc::new(RefCell::new(
                PlayerState::default(),
            )));
            let page = &library.page;
            let window = shown_at(page, width);
            let cards = descendants_with_class(page.upcast_ref(), "okp-library-source");
            let [here, server] = [&cards[0], &cards[1]].map(|card| bounds(card, page));
            assert_eq!(
                server.1 == here.1,
                side_by_side,
                "at {width}: {here:?} {server:?}"
            );
            assert_eq!(
                [here.2 - here.0, server.2 - server.0],
                [360, 360],
                "at {width}"
            );
            assert!(
                server.0 >= here.2 || server.1 >= here.3,
                "at {width}: one covers the other"
            );
            let right = here.2.max(server.2);
            assert!(
                (here.0 - (width - right)).abs() <= 1,
                "at {width}: not in the middle"
            );
            // What is under the edge of the window is reached by scrolling.
            let scroller = cards[1]
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            assert!(
                scroller.vadjustment().upper() >= f64::from(here.3.max(server.3)),
                "at {width}: the page scrolls to {} and its cards end at {}",
                scroller.vadjustment().upper(),
                here.3.max(server.3)
            );
            window.destroy();
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_controls_of_the_stage_share_a_row_that_has_room_and_stay_in_their_place() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        for (width, one_row) in [(440, false), (700, true), (1900, true)] {
            let state = Rc::new(RefCell::new(PlayerState::default()));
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
            lyrics.open_preview(&state, LyricsPreviewMode::Synced);
            let surface = lyrics.widget();
            let window = shown_at(surface, width);
            descendants_with_class(surface.upcast_ref(), "okp-lyrics-tool-button")
                .into_iter()
                .filter_map(|button| button.downcast::<gtk::ToggleButton>().ok())
                .find(|button| button.label().as_deref() == Some("Stage"))
                .expect("the Stage button")
                .emit_clicked();
            settle_main_loop(40);
            let controls: Vec<_> =
                descendants_with_class(surface.upcast_ref(), "okp-stage-control")
                    .iter()
                    .map(|control| bounds(control, surface))
                    .collect();
            let same_row = controls.iter().all(|control| control.1 == controls[0].1);
            assert_eq!(same_row, one_row, "at {width}: {controls:?}");
            // The player's bar is right under the place the page keeps for them.
            let place = &descendants_with_class(surface.upcast_ref(), "okp-stage-controls")[0];
            let floor = bounds(place, surface).3;
            for (index, control) in controls.iter().enumerate() {
                assert!(
                    control.0 >= 0 && control.2 <= width && control.3 <= floor,
                    "at {width}: {control:?} ends below {floor}"
                );
                assert!(
                    controls[index + 1..]
                        .iter()
                        .all(|next| next.0 >= control.2 || next.1 >= control.3),
                    "at {width}: {controls:?}"
                );
            }
            window.destroy();
        }
    });
}
