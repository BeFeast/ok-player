//! #1914: the button over an episode whose server has a mark for the titles, with a real engine.

use super::*;
use crate::skip_intro::SkipIntro;

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_press_of_skip_intro_goes_to_the_end_of_the_titles_and_nothing_else_does() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "One")]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let skip = SkipIntro::new(&player.state);
        let stage = gtk::Overlay::new();
        stage.set_child(Some(&gtk::DrawingArea::new()));
        stage.add_overlay(skip.widget());
        let panel = gtk::Revealer::new();
        panel.set_halign(gtk::Align::End);
        panel.set_transition_type(gtk::RevealerTransitionType::None);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list.set_size_request(300, 200);
        panel.set_child(Some(&list));
        stage.add_overlay(&panel);
        skip.stand_clear_of(&panel);
        let window = gtk::Window::builder()
            .default_width(900)
            .default_height(700)
            .child(&stage)
            .build();
        window.present();
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        // The clock hardly moves, so that it tells where a press went, however late this looks.
        let slowly = [("speed".to_owned(), "0.01".to_owned())];
        let state = player.state.borrow();
        state.mpv.as_ref().unwrap().apply_options(&slowly).unwrap();
        drop(state);
        let place = || {
            let state = player.state.borrow();
            let mpv = state.mpv.as_ref().unwrap();
            mpv.observed_playback_state().time_pos.unwrap_or(0.0)
        };
        let shown = || {
            skip.update(true, 700, 100.0);
            skip.widget().is_visible() && skip.widget().opacity() > 0.0
        };
        // Who gets a click in the middle of the button.
        let takes_clicks = || {
            let Some(at) = skip.widget().compute_bounds(&stage) else {
                return false;
            };
            let (x, y) = (at.x() + at.width() / 2.0, at.y() + at.height() / 2.0);
            let under = stage.pick(x.into(), y.into(), gtk::PickFlags::DEFAULT);
            under.is_some_and(|it| it == *skip.widget() || it.is_ancestor(skip.widget()))
        };
        let arrives = |what: &str| {
            player.until(what, || (place() - INTRO_END).abs() <= 0.5);
            assert!(!shown(), "{what}: it stays away");
        };

        player.until("the button", shown);
        assert!(place() < INTRO_END - 5.0, "nothing is skipped by itself");
        skip.update(false, 700, 100.0);
        assert!(!skip.widget().is_visible(), "a page or the mini player");
        assert!(!skip.press(), "what is not on the screen takes no Return");
        player.until("it is laid out", || shown() && takes_clicks());

        // The second click of a double click is not for the picture, and does nothing.
        skip.widget().emit_clicked();
        assert!(!shown(), "nobody sees it from now on");
        assert!(takes_clicks(), "the picture would get the second click");
        skip.widget().emit_clicked();
        assert!(!skip.press(), "nor a second Return");
        arrives("after a double click");
        player.until("the picture has its clicks back", || !takes_clicks());
        let state = player.state.borrow();
        let playback = state.mpv.as_ref().unwrap().observed_playback_state();
        drop(state);
        assert!(!playback.paused && !window.is_fullscreen());

        assert!(seek_absolute(&player.state, 3.0));
        player.until("the viewer goes back into the titles", shown);
        assert!(skip.press(), "Return");
        arrives("after Return");

        assert!(seek_absolute(&player.state, 3.0));
        player.until("back in the titles once more", shown);
        let edge = skip.widget().margin_end();
        panel.set_reveal_child(true);
        player.until("it stands beside the panel", || {
            shown() && skip.widget().margin_end() == edge + 300
        });
        list.set_size_request(800, 200);
        player.until("the panel leaves no room", || !shown());
        assert!(!skip.press(), "Return presses nothing that is not there");
        assert!(place() < 5.0);
        panel.set_reveal_child(false);
        player.until("the panel is gone", || {
            shown() && skip.widget().margin_end() == edge
        });
        window.destroy();
    });
}

/// The next episode opens by itself from a saved row, and not from the page of a title.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_episode_that_up_next_opens_by_itself_has_its_own_button() {
    on_gtk_thread(|| {
        let server = folder_queue::a_folder_of_videos();
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let skip = SkipIntro::new(&player.state);
        let shown = || {
            skip.update(true, 700, 100.0);
            skip.widget().is_visible()
        };
        player.library.open_root(MOVIES);
        player.settle();
        let rows = player.library.model.borrow().path[0].entries.clone();
        player.library.open_folder(&rows[0]);
        player.settle();
        let rows = player.library.model.borrow().path[1].entries.clone();
        player
            .library
            .open_details(rows[0].clone(), FILM.to_owned(), 0.0);
        player.settle();
        let page = player.library.details_box.upcast_ref();
        let play = crate::tests::descendants_with_class(page, "okp-library-primary-btn")
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::Button>().ok())
            .expect("Play");
        play.emit_clicked();
        player.settle();
        film_has_loaded(&player);
        player.until("the button of the first", shown);

        go_to_next_row(&player);
        film_has_loaded(&player);
        player.until("the button of the next", shown);
        let asked = |id: &str| {
            let lines = server.host.lines.lock().unwrap();
            let path = format!("/MediaSegments/{id}?");
            lines.iter().filter(|line| line.contains(&path)).count()
        };
        assert_eq!([asked(FILM), asked(OTHER), asked(EPISODE)], [1, 1, 0]);
        assert!(skip.press());
        player.until("the end of its titles", || {
            let state = player.state.borrow();
            let mpv = state.mpv.as_ref().unwrap();
            let at = mpv.observed_playback_state().time_pos;
            at.is_some_and(|at| at >= INTRO_END - 0.5)
        });
    });
}
