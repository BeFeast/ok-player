//! A row of Up Next that does not open: Retry (#1659), the pause it leaves behind (#1660), and the
//! same address opened from elsewhere (#1657).

use super::super::album_places::RECORDS;
use super::*;
use okp_session::history::EngineReport;

/// Another length than that of the songs: the engine tells a pause before it, so what it says once it
/// has this file is no longer about the row before.
const SHORT: f64 = 90.0;
const PAGE: &str = "https://www.youtube.com/watch?v=SameVideo01";

impl Queue {
    /// Next goes to `row`, which breaks off.
    fn next_fails_as(&self, row: PlaylistItem) {
        self.add_next(row);
        let state = &self.player.state;
        assert!(crate::playlist_ops::navigate_playlist(state, 1));
        self.breaks_off();
    }

    /// The engine tells that the row in front has ended with an error, as after a lost network.
    fn breaks_off(&self) {
        let state = &self.player.state;
        let path = match state.borrow().playlist.list().current().unwrap() {
            PlaylistItem::Url(url) => url.clone(),
            PlaylistItem::Local(path) => path.display().to_string(),
        };
        let entry = state.borrow().current_engine_entry;
        crate::playlist_ops::apply_endfile_error(state, -13, entry, Some(&path), &[]);
        let failed = network_media::MediaLoadState::Failed;
        assert_eq!(state.borrow().media_load_state, failed);
    }

    /// The row has failed. A pause that was the player's own is over with it, before anything else is
    /// chosen: `of_the_viewer` alone lasts.
    fn has_no_pause_but(&self, of_the_viewer: bool) {
        assert!(!self.player.state.borrow().history.is_held());
        let is_paused = || self.player.playback().paused;
        self.player
            .until("the pause is over", || is_paused() == of_the_viewer);
    }

    /// Put a file of [`SHORT`] after the song in front.
    fn add_short(&self) -> PathBuf {
        let file = self.player.folder.join("short.wav");
        fs::write(&file, wav(SHORT as u32)).unwrap();
        self.add_next(PlaylistItem::Local(file.clone()));
        file
    }

    /// Next goes to that file, and it plays or is paused.
    fn next_is(&self, file: &Path, paused: bool) {
        let state = &self.player.state;
        assert!(crate::playlist_ops::navigate_playlist(state, 1));
        assert!(self.player.plays(file));
        self.player.until("the short file is loaded", || {
            let playback = self.player.playback();
            let is_it = |length: f64| (length - SHORT).abs() < 1.0;
            playback.time_pos.is_some() && playback.duration.is_some_and(is_it)
        });
        if !paused {
            let is_paused = || self.player.playback().paused;
            self.player.until("it plays", || !is_paused());
        }
        assert_eq!(self.player.playback().paused, paused);
    }

    fn without_yt_dlp(&self) {
        let missing = okp_core::url_resolver::UrlResolverMode::Missing;
        let mut state = self.player.state.borrow_mut();
        state.url_resolver.configure(missing, None, None).unwrap();
    }

    fn plays(&self, title: &str) {
        assert_eq!(self.current().as_deref(), Some(title));
        self.is_in_front(true);
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_opens_the_row_again_and_up_next_stays() {
    on_gtk_thread(|| {
        for what in ["a song", "a link", "a file", "a song of a private session"] {
            let private = what == "a song of a private session";
            let queue = Queue::in_session(private, [REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            let link = queue.clip();
            let file = queue.player.folder.join("a file.wav");
            fs::write(&file, wav(LENGTH as u32)).unwrap();
            match what {
                "a link" => queue.next_fails_as(PlaylistItem::Url(link)),
                "a file" => queue.next_fails_as(PlaylistItem::Local(file)),
                _ => {
                    assert!(crate::playlist_ops::navigate_playlist(state, 1));
                    queue.breaks_off();
                }
            }
            crate::playback::set_private_session(&mut state.borrow_mut(), false);
            let (rows, current) = (queue.rows(), queue.current());
            // The viewer paused before that, and now asks for the song.
            state
                .borrow()
                .mpv
                .as_ref()
                .unwrap()
                .set_paused(true)
                .unwrap();
            queue
                .player
                .until("it is paused", || queue.player.playback().paused);
            crate::playlist_ops::retry_failed_media(state);
            assert_eq!(queue.rows(), rows, "{what}");
            assert_eq!(queue.current(), current, "{what}");
            assert_eq!(queue.player.lanes(), (MediaLane::Music, None), "{what}");
            queue.is_loaded(false);
            assert_eq!(state.borrow().playlist.is_private(), private, "{what}");
            assert_eq!(
                crate::playlist_ops::names_nothing(&state.borrow()),
                private,
                "{what}"
            );
            assert!(crate::playlist_ops::navigate_playlist(state, 1));
            let next = if what.starts_with("a song") {
                THIRD
            } else {
                SECOND
            };
            queue.plays(next);
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_of_the_only_song_of_an_album_is_no_outside_open() {
    on_gtk_thread(|| {
        let queue = Queue::of([REFUSED, SECOND, THIRD]);
        let state = &queue.player.state;
        assert!(state.borrow_mut().playlist.clear_queue());
        assert_eq!(queue.rows(), [REFUSED]);
        queue.breaks_off();
        crate::playlist_ops::retry_failed_media(state);
        assert_eq!(queue.player.lanes(), (MediaLane::Music, None));
        assert_eq!(queue.rows(), [REFUSED]);
    });
}

/// The row names a time, or it was open before a private session that is over by now.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_goes_on_where_the_row_broke_off_and_as_public_as_it_was() {
    on_gtk_thread(|| {
        for private in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            queue.add_next(PlaylistItem::Url(format!("{}#t=10", queue.clip())));
            assert!(crate::playlist_ops::navigate_playlist(state, 1));
            let clip = PlaylistItem::Url(queue.clip());
            let title = okp_core::nfo_metadata::HistoryTitleUpdate::Preserve;
            state
                .borrow_mut()
                .history
                .record_source_with_title(&clip, 40.0, LENGTH, false, false, title);
            crate::playback::set_private_session(&mut state.borrow_mut(), private);
            crate::playback::set_private_session(&mut state.borrow_mut(), false);
            assert_eq!(state.borrow().playlist.is_private(), private);
            queue.breaks_off();
            crate::playlist_ops::retry_failed_media(state);
            let start = state.borrow().pending_resume;
            assert_eq!(start.map(|start| start.target.seconds), Some(40.0));
            assert!(!crate::playlist_ops::names_nothing(&state.borrow()));
            assert!(!state.borrow().history.is_source_suppressed(&clip));
            assert_eq!(queue.rows().len(), 4);
        }
    });
}

/// The viewer moved in it a moment before that, and History has saved only an earlier place.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_knows_a_move_that_history_has_not_saved_yet() {
    on_gtk_thread(|| {
        let queue = Queue::of([REFUSED, SECOND, THIRD]);
        let state = &queue.player.state;
        queue.add_next(PlaylistItem::Url(queue.clip()));
        assert!(crate::playlist_ops::navigate_playlist(state, 1));
        queue.is_loaded(false);
        for at in [30.0, 80.0] {
            let report = EngineReport {
                status: okp_core::player::PlaybackStatus::Playing,
                time_pos: Some(at),
                duration: Some(LENGTH),
                ..EngineReport::default()
            };
            let mut state = state.borrow_mut();
            let _ = state.history.refresh(report);
            if at < 50.0 {
                state.history.save_progress();
            }
        }
        queue.breaks_off();
        crate::playlist_ops::retry_failed_media(state);
        let start = state.borrow().pending_resume;
        assert_eq!(start.map(|start| start.target.seconds), Some(80.0));
    });
}

/// A page that is no YouTube video, and yt-dlp is missing: the step to it fails at once.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_of_a_page_that_failed_at_once_keeps_up_next() {
    on_gtk_thread(|| {
        let page = "https://x.com/someone/status/1234567890";
        for by in ["next", "a refusal"] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            queue.add_next(PlaylistItem::Url(page.to_owned()));
            queue.without_yt_dlp();
            if by == "next" {
                assert!(!crate::playlist_ops::navigate_playlist(state, 1));
            } else {
                queue.refuse();
            }
            assert_eq!(queue.current().as_deref(), Some(page), "{by}");
            let rows = queue.rows();
            crate::playlist_ops::retry_failed_media(state);
            assert_eq!(queue.player.lanes(), (MediaLane::Music, None), "{by}");
            assert_eq!(queue.rows(), rows, "{by}");
            assert_eq!(state.borrow().current_url.as_deref(), Some(page), "{by}");
        }
    });
}

/// Up Next holds the address, and the viewer opens it from History, with Open URL or by a link.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_video_that_up_next_holds_sets_the_album_aside_when_it_is_opened_from_elsewhere() {
    on_gtk_thread(|| {
        for by in ["history", "open url", "a link", "a file"] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            let file = queue.player.folder.join("a file.wav");
            fs::write(&file, wav(LENGTH as u32)).unwrap();
            let row = match by {
                "a file" => PlaylistItem::Local(file.clone()),
                _ => PlaylistItem::Url(queue.clip()),
            };
            queue.add_next(row);
            let rows = queue.rows();
            match by {
                "history" => assert!(crate::playlist_ops::load_history_url(state, queue.clip())),
                "open url" => crate::playlist_ops::load_media_url(state, queue.clip()),
                "a link" => crate::playlist_ops::load_link_url(state, queue.clip()),
                _ => crate::playlist_ops::load_media_path(state, file),
            }
            let lanes = (MediaLane::Video, Some(MediaLane::Music));
            assert_eq!(queue.player.lanes(), lanes, "{by}");
            queue.player.return_to_film(); // the pill, and here it brings the album back
            assert_eq!(queue.player.lanes().0, MediaLane::Music, "{by}");
            assert_eq!(queue.rows(), rows, "{by}");
            assert_eq!(queue.current().as_deref(), Some(REFUSED), "{by}");
        }
    });
}

/// Next on the Music bar, or a click in its queue, reaches a page that cannot be looked up.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_step_that_does_not_open_pauses_nothing() {
    on_gtk_thread(|| {
        for click in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            queue.is_in_front(true);
            queue.add_next(PlaylistItem::Url(PAGE.to_owned()));
            queue.without_yt_dlp();
            let state = &queue.player.state;
            queue.music.update();
            if click {
                queue.music.click_in_queue(1);
            } else {
                queue.music.click_next();
            }
            assert_eq!(queue.current().as_deref(), Some(PAGE));
            let failed = network_media::MediaLoadState::Failed;
            assert_eq!(state.borrow().media_load_state, failed);
            queue.music.click_next();
            queue.plays(SECOND);
        }
    });
}

/// What follows a refused song waits for Play in a pause of the player's own, and breaks off there.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_row_that_waited_and_did_not_open_leaves_only_the_pause_of_the_viewer() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            // Set aside under a film meanwhile, or not.
            for away in [false, true] {
                let queue = Queue::of([REFUSED, SECOND, THIRD]);
                let state = &queue.player.state;
                let file = queue.add_short();
                queue.add_next(PlaylistItem::Url(queue.clip()));
                state.borrow_mut().playlist.set_auto_advance(false);
                if paused {
                    crate::playback::toggle_play_pause(state);
                    queue
                        .player
                        .until("it is paused", || queue.player.playback().paused);
                }
                queue.refuse();
                queue.is_loaded(true);
                if away {
                    queue.player.open_local("film.mkv");
                    queue.player.until("the engine left the row", || {
                        queue.player.playback().time_pos.is_none()
                    });
                    queue.player.return_to_film();
                    queue.is_loaded(true);
                }
                assert_eq!(state.borrow().history.is_held(), !paused);
                queue.breaks_off();
                queue.has_no_pause_but(paused);
                queue.next_is(&file, paused);
            }
        }
    });
}

/// The same for a page that is looked up while it waits, and is not found.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_page_that_is_not_found_leaves_only_the_pause_of_the_viewer() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            let file = queue.add_short();
            queue.add_next(PlaylistItem::Url(PAGE.to_owned()));
            let finds_nothing = queue.player.folder.join("yt-dlp");
            okp_test_fixtures::write_executable(&finds_nothing, "#!/bin/sh\nexit 1\n");
            {
                let mut state = state.borrow_mut();
                let mode = okp_core::url_resolver::UrlResolverMode::Executable;
                let path = Some(finds_nothing.to_string_lossy().into_owned());
                state.url_resolver.configure(mode, path, None).unwrap();
                state.playlist.set_auto_advance(false);
            }
            if paused {
                crate::playback::toggle_play_pause(state);
                let is_paused = || queue.player.playback().paused;
                queue.player.until("it is paused", is_paused);
            }
            queue.refuse();
            assert_eq!(queue.current().as_deref(), Some(PAGE));
            assert_eq!(state.borrow().history.is_held(), !paused);
            queue.player.until("the page is not found", || {
                crate::playlist_ops::poll_url_resolution(state);
                state.borrow().media_load_state == network_media::MediaLoadState::Failed
            });
            queue.has_no_pause_but(paused);
            queue.next_is(&file, paused);
        }
    });
}

/// The row waits, and the viewer goes on with Next instead of Play.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn next_ends_the_pause_that_is_the_players_own() {
    on_gtk_thread(|| {
        for whose in ["the player", "the viewer", "the viewer by now"] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            state.borrow_mut().playlist.set_auto_advance(false);
            let switches_to = |paused: bool| {
                crate::playback::toggle_play_pause(state);
                let is_paused = || queue.player.playback().paused;
                queue
                    .player
                    .until("the pause is switched", || is_paused() == paused);
            };
            if whose == "the viewer" {
                switches_to(true);
            }
            queue.refuse();
            queue.is_loaded(true);
            if whose == "the viewer by now" {
                switches_to(false);
                switches_to(true);
            }
            let file = queue.add_short();
            queue.next_is(&file, whose != "the player");
        }
    });
}

/// A double click on the picture of what waits asks for the full screen. The pause is after it whose
/// it was before.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_double_click_for_the_full_screen_leaves_the_pause_to_whom_it_belongs() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            state.borrow_mut().playlist.set_auto_advance(false);
            let until = |what: &str, paused: bool| {
                let is_paused = || queue.player.playback().paused;
                queue.player.until(what, || is_paused() == paused);
            };
            if paused {
                crate::playback::toggle_play_pause(state);
                until("the viewer pauses", true);
            }
            queue.refuse();
            queue.is_loaded(true);
            let window = gtk::ApplicationWindow::builder().build();
            let picture = gtk::DrawingArea::new();
            window.set_child(Some(&picture));
            let no_drag = Rc::new(Cell::new(false));
            crate::mpv_bridge::connect_video_clicks(
                picture.upcast_ref(),
                &window,
                Rc::clone(state),
                no_drag,
            );
            let click = picture
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(Result::ok)
                .find_map(|controller| controller.downcast::<gtk::GestureClick>().ok())
                .expect("the picture takes clicks");
            click.emit_by_name::<()>("released", &[&1, &0.0, &0.0]);
            until("the first click plays", false);
            click.emit_by_name::<()>("released", &[&2, &0.0, &0.0]);
            until("the second click takes that back", true);
            assert_eq!(state.borrow().history.is_held(), !paused);
            window.destroy();
            let file = queue.add_short();
            queue.next_is(&file, paused);
        }
    });
}

/// The viewer clicks a film in History whose disk is silent, goes back to what waits, and clicks its
/// picture. One click is Play, and the last choice. Two are the full screen, and choose nothing.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_double_click_for_the_full_screen_does_not_give_up_a_film_whose_disk_is_silent() {
    use crate::history_actions::tests::SilentDisk;

    on_gtk_thread(|| {
        for (what, given_up) in [
            ("one click", true),
            ("one long press", true),
            ("one click, and then another film", false),
            ("a double click", false),
        ] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            state.borrow_mut().playlist.set_auto_advance(false);
            queue.refuse();
            queue.is_loaded(true);
            let (_disk, answers) = std::sync::mpsc::channel();
            let reader = std::sync::Arc::new(SilentDisk(std::sync::Mutex::new(answers)));
            {
                let mut state = state.borrow_mut();
                let row = state.playlist.list().current().cloned().unwrap();
                state.playlist = okp_session::playlist::SessionPlaylist::with_reader(
                    std::sync::Arc::new(|| {}),
                    reader,
                );
                let opened = okp_session::playlist::OpenOutcome::Opened;
                state.playlist.followed_open(row, opened);
            }
            let look_for = |name: &str| {
                let film = PlaylistItem::Local(format!("/media/share/{name}.mkv").into());
                crate::history_view::open_history_source(state, film);
            };
            look_for("film");
            let looks = || state.borrow().playlist.looks_for().is_some();
            assert!(looks());

            let window = gtk::ApplicationWindow::builder().build();
            let picture = gtk::DrawingArea::new();
            window.set_child(Some(&picture));
            crate::mpv_bridge::connect_video_clicks(
                picture.upcast_ref(),
                &window,
                Rc::clone(state),
                Rc::new(Cell::new(false)),
            );
            let click = picture
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(Result::ok)
                .find_map(|controller| controller.downcast::<gtk::GestureClick>().ok())
                .expect("the picture takes clicks");
            // As GTK tells it: "stopped" comes once no second press can follow the first.
            let pressed = |count: i32| click.emit_by_name::<()>("pressed", &[&count, &0.0, &0.0]);
            let released = |count: i32| click.emit_by_name::<()>("released", &[&count, &0.0, &0.0]);
            let stopped = || click.emit_by_name::<()>("stopped", &[]);
            pressed(1);
            if what == "one long press" {
                stopped();
                assert!(looks(), "nothing is chosen before the release");
            }
            released(1);
            queue
                .player
                .until("the click plays", || !queue.player.playback().paused);
            match what {
                "one click" => {
                    assert!(looks(), "a second click can follow");
                    stopped();
                }
                "one click, and then another film" => {
                    look_for("another film");
                    stopped();
                }
                "a double click" => {
                    pressed(2);
                    released(2);
                    stopped();
                }
                _ => {}
            }
            assert_eq!(looks(), !given_up, "{what}");
            window.destroy();
        }
    });
}

/// The row that waits is dragged to its end, or its library is refused while it is set aside. What
/// takes its place waits in the same pause.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_takes_the_place_of_a_waiting_row_waits_as_it_did() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            for away in [false, true] {
                let queue = Queue::of([REFUSED, SECOND, THIRD]);
                let state = &queue.player.state;
                let file = queue.player.folder.join("a file.wav");
                fs::write(&file, wav(LENGTH as u32)).unwrap();
                {
                    let mut state = state.borrow_mut();
                    let row = vec![PlaylistItem::Local(file.clone())];
                    let current = state.playlist.list().current().cloned();
                    let mode = QueueInsertMode::Append;
                    let outcome = state.playlist.queue(row, mode, current.as_ref());
                    assert!(matches!(outcome, QueueOutcome::Queued(1)));
                    state.playlist.set_auto_advance(false);
                }
                if paused {
                    crate::playback::toggle_play_pause(state);
                    let is_paused = || queue.player.playback().paused;
                    queue.player.until("it is paused", is_paused);
                }
                queue.refuse();
                queue.is_loaded(true);
                if away {
                    queue.player.open_local("film.mkv");
                    queue.player.until("the engine left the row", || {
                        queue.player.playback().time_pos.is_none()
                    });
                    refuse(&queue.server, &[MUSIC, RECORDS]);
                    queue.player.library.open_root(RECORDS);
                    queue.player.settle();
                    queue.player.return_to_film();
                    assert!(queue.player.plays(&file));
                } else {
                    state.borrow_mut().playlist.set_auto_advance(true);
                    assert!(crate::playlist_ops::advance_playlist_on_eof(state));
                    assert_eq!(queue.current().as_deref(), Some(THIRD));
                }
                let state = state.borrow();
                assert_eq!(state.history.is_held(), !paused, "{away}");
                assert!(!away || state.history.awaiting_play());
            }
        }
    });
}

/// The one that takes the place of a waiting row cannot be opened at all.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_failure_in_the_place_of_a_waiting_row_leaves_only_the_pause_of_the_viewer() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            for away in [false, true] {
                let queue = Queue::of([REFUSED, SECOND, THIRD]);
                let state = &queue.player.state;
                state.borrow_mut().playlist.set_auto_advance(false);
                if paused {
                    crate::playback::toggle_play_pause(state);
                    let is_paused = || queue.player.playback().paused;
                    queue.player.until("it is paused", is_paused);
                }
                queue.refuse();
                queue.is_loaded(true);
                // They follow the row that waits, the page first.
                let file = queue.add_short();
                queue.add_next(PlaylistItem::Url(PAGE.to_owned()));
                queue.without_yt_dlp();
                if away {
                    queue.player.open_local("film.mkv");
                    queue.player.until("the engine left the row", || {
                        queue.player.playback().time_pos.is_none()
                    });
                    refuse(&queue.server, &[MUSIC, RECORDS]);
                    queue.player.library.open_root(RECORDS);
                    queue.player.settle();
                    queue.player.return_to_film();
                } else {
                    state.borrow_mut().playlist.set_auto_advance(true);
                    crate::playlist_ops::advance_playlist_on_eof(state);
                }
                assert_eq!(queue.current().as_deref(), Some(PAGE), "{away}");
                queue.next_is(&file, paused);
            }
        }
    });
}

/// A second library is refused while a song waits, and nothing is left to follow it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_refusal_leaves_only_the_pause_of_the_viewer() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            state.borrow_mut().playlist.set_auto_advance(false);
            if paused {
                crate::playback::toggle_play_pause(state);
                queue
                    .player
                    .until("it is paused", || queue.player.playback().paused);
            }
            queue.refuse();
            queue.is_loaded(true);
            let everything = [MUSIC, RECORDS];
            refuse(&queue.server, &everything);
            for library in everything {
                queue.player.library.open_root(library);
                queue.player.settle();
            }
            assert!(queue.rows().is_empty(), "{:?}", queue.rows());
            assert!(!state.borrow().lanes.is_loaded());
            let is_paused = || queue.player.playback().paused;
            queue
                .player
                .until("the pause is settled", || is_paused() == paused);
        }
    });
}
