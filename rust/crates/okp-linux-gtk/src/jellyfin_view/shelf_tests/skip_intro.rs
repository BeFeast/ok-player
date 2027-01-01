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
        let window = gtk::Window::builder().child(&stage).build();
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
            skip.update(true, 700, 100.0, false);
            skip.widget().is_visible()
        };
        let arrives = |what: &str| {
            player.until(what, || (place() - INTRO_END).abs() <= 0.5);
            assert!(!shown(), "{what}: it stays away");
        };

        player.until("the button", shown);
        assert!(place() < INTRO_END - 5.0, "nothing is skipped by itself");
        skip.update(false, 700, 100.0, false);
        assert!(!skip.widget().is_visible(), "a page or the mini player");
        assert!(!skip.press(), "what is not on the screen takes no Return");
        assert!(shown());
        skip.widget().emit_clicked();
        assert!(!skip.widget().is_visible(), "at once");
        arrives("after a click");

        assert!(seek_absolute(&player.state, 3.0));
        player.until("the viewer goes back into the titles", shown);
        assert!(skip.press(), "Return");
        arrives("after Return");
        window.destroy();
    });
}
