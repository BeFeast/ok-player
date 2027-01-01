//! A film of the library that played when the window closed comes back in the next start (#1476).

mod album_places;
mod content_switch;
mod refused_queue;
mod up_next;

use super::*;
use crate::queue_resume::{begin_queue_resume, poll_queue_resume, save_queue_for_next_start};

const DOCUMENT: &str = "queue-resume-jellyfin.json";

impl Player {
    /// A start of the player that nobody signed in yet, with its engine.
    pub(super) fn plain_start(folder: &Path) -> Self {
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(folder.join("settings.json")),
            history: history::HistoryStore::open_test(folder.join("history.json")),
            ..PlayerState::default()
        }));
        begin_queue_resume(&state, false);
        let library = LibrarySurface::new(Rc::clone(&state));
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        state.borrow_mut().mpv = Some(mpv);
        state.borrow_mut().queue_resume.player_ready();
        Self::signed_out(folder, state, library)
    }

    /// The film of the last start is on screen and waits.
    pub(super) fn shows_the_film(&self) -> String {
        self.until("the queue is shown", || {
            poll_queue_resume(&self.state);
            self.state.borrow().current_url.is_some()
        });
        self.stream()
    }

    fn card(&self) -> String {
        let state = self.state.borrow();
        assert_eq!(
            state.media_load_state,
            network_media::MediaLoadState::Failed
        );
        state.last_load_diagnostic.as_ref().unwrap().message.clone()
    }

    pub(super) fn playback(&self) -> PlaybackState {
        let state = self.state.borrow();
        state.mpv.as_ref().unwrap().observed_playback_state()
    }

    pub(super) fn paused_at(&self, place: f64) -> bool {
        let playback = self.playback();
        playback.paused
            && playback
                .time_pos
                .is_some_and(|time| (time - place).abs() < 1.0)
            && !okp_core::jellyfin::is_unavailable_playlist_stream(&self.stream())
    }

    fn document(&self) -> PathBuf {
        self.folder.join(DOCUMENT)
    }

    pub(super) fn close(self) {
        if let Some(writer) = save_queue_for_next_start(&self.state, WAIT) {
            writer.join().unwrap();
        }
        self.state.borrow_mut().mpv.take();
    }

    /// Watch the film up to 60 seconds and close the window. A file is next.
    pub(super) fn watched(server: &Server, folder: &Path) -> f64 {
        let player = Self::plain_start(folder);
        player.sign_in(server);
        player.open(FILM);
        player.until("the film plays at its place", || {
            player.playback().time_pos.is_some_and(|time| time > 60.2)
        });
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        let next = folder.join("next.wav");
        fs::write(&next, wav(5)).unwrap();
        assert!(matches!(
            crate::playlist_ops::queue_playlist_items(
                &player.state,
                vec![PlaylistItem::Local(next)],
                okp_core::playlist::QueueInsertMode::PlayNext
            ),
            QueueOutcome::Queued(1)
        ));
        let state = player.state.borrow();
        state.mpv.as_ref().unwrap().set_paused(true).unwrap();
        drop(state);
        player.until("the film is paused", || player.playback().paused);
        let left = player.playback().time_pos.unwrap();
        let document = player.document();
        player.close();
        assert!(document.exists());
        left
    }
}

fn server() -> Server {
    Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0)])
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_film_waits_for_the_sign_in_and_then_is_back_paused_where_it_was() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());

        let player = Player::plain_start(folder.path());
        let waiting = player.shows_the_film();
        assert!(player.card().starts_with("Sign in to Jellyfin"));
        {
            let state = player.state.borrow();
            let view = state.playlist.queue_view(None);
            assert_eq!(view.rows.len(), 2);
            assert!(view.rows[0].unavailable_reason.is_some());
            assert!(state.playlist.has_entry_titles());
        }
        // Retry and a click on the row say the same and load nothing.
        crate::playlist_ops::load_media_url(&player.state, waiting.clone());
        assert!(!crate::playlist_ops::jump_playlist_index(&player.state, 0));
        player.settle();
        // The second time the toast has the same text, which is no change of the label.
        assert_eq!(player.told("Sign in to Jellyfin"), 1);
        assert_eq!(player.stream(), waiting);
        assert!(player.document().exists());

        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
        assert_eq!(
            player.library.playing_item(&player.stream()).as_deref(),
            Some(FILM)
        );
        assert!(player.state.borrow().history.awaiting_play());
        assert!(!player.document().exists(), "one quit, one start");
        {
            let state = player.state.borrow();
            let list = state.playlist.list();
            assert_eq!((list.len(), list.current_index()), (2, Some(0)));
        }

        // A song parks it. Its address opens again, also when the library lists the film no more.
        let address = player.stream();
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        player.play_song("song.wav");
        player.until("the song plays", || {
            player.playback().time_pos.is_some_and(|time| time < 30.0) && !player.playback().paused
        });
        player.poll();
        player.return_to_film();
        player.settle();
        player.until("the film is back again", || player.paused_at(left));
        assert_eq!(player.stream(), address);
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn another_account_neither_opens_nor_loses_the_film() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());

        let player = Player::plain_start(folder.path());
        let waiting = player.shows_the_film();
        server.host.account.store(2, Ordering::SeqCst);
        player.sign_in(&server);
        assert!(player.card().contains("another Jellyfin account"));
        assert_eq!(player.stream(), waiting);
        // It signs out; the film is not one of its rows.
        player.library.sign_out();
        player.settle();
        assert_eq!(player.stream(), waiting);
        assert!(player.card().starts_with("Sign in to Jellyfin"));
        player.close();

        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        server.host.account.store(1, Ordering::SeqCst);
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_opened_while_the_server_is_asked_stays() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());

        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.shows_the_film();
        assert!(!player.library.queue.is_idle(), "it asks at once");
        let other = player.open_local("other.mkv");
        player.settle();
        assert!(player.plays(&other));
        let items = player.state.borrow().playlist.list().items().to_vec();
        assert_eq!(items, [PlaylistItem::Local(other)]);
        assert!(!player.document().exists());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_server_that_is_away_keeps_the_film_for_retry_and_for_the_next_start() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());

        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.away.store(true, Ordering::SeqCst);
        let waiting = player.shows_the_film();
        player.settle();
        assert!(player.card().contains("Your place is kept"));
        // A song comes and goes meanwhile.
        player.play_song("song.wav");
        player.poll();
        player.return_to_film();
        player.settle();
        assert_eq!(player.stream(), waiting);
        player.close();

        let player = Player::plain_start(folder.path());
        player.sign_in(server_back(&server));
        server.host.away.store(true, Ordering::SeqCst);
        let waiting = player.shows_the_film();
        player.settle();
        server.host.away.store(false, Ordering::SeqCst);
        crate::playlist_ops::load_media_url(&player.state, waiting);
        player.settle();
        player.until("Retry brings the film back", || player.paused_at(left));
    });
}

fn server_back(server: &Server) -> &Server {
    server.host.away.store(false, Ordering::SeqCst);
    server
}

impl Player {
    /// The film came back in a new start.
    fn returned(server: &Server, folder: &Path) -> (Self, f64) {
        let left = Self::watched(server, folder);
        let player = Self::plain_start(folder);
        player.shows_the_film();
        player.sign_in(server);
        player.until("the film is back at its place", || player.paused_at(left));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        (player, left)
    }

    fn set_private(&self, private: bool) {
        crate::playback::set_private_session(&mut self.state.borrow_mut(), private);
        if !private {
            self.library.resume_queue(None);
        }
        self.settle();
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_new_content_policy_brings_the_film_back_and_a_sign_out_leaves_it_waiting() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        let first = player.stream();
        player.library.set_show_adult(true);
        player.settle();
        assert_ne!(player.stream(), first, "the core withdrew that address");
        player.until("the film is back", || player.paused_at(left));

        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        poll_queue_resume(&player.state);
        player.library.sign_out();
        player.settle();
        assert!(player.card().starts_with("Sign in to Jellyfin"));
        assert_eq!(player.state.borrow().playlist.list().len(), 2);
        player.close();
        let next = Player::plain_start(folder.path());
        next.shows_the_film();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_session_over_the_waiting_film_costs_nothing() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        let waiting = player.shows_the_film();
        player.set_private(true);
        // The sign-in happens in it, so the core names no profile.
        player.sign_in(&server);
        assert_eq!(player.stream(), waiting);
        player.set_private(false);
        player.until("the film is back at its place", || player.paused_at(left));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        let document = player.document();
        assert!(!document.exists());
        player.close();
        assert!(
            document.exists(),
            "it was not played in the private session"
        );

        // What is queued in it stays private.
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.set_private(true);
        let song = folder.path().join("private.wav");
        fs::write(&song, wav(5)).unwrap();
        crate::playlist_ops::queue_playlist_items(
            &player.state,
            vec![PlaylistItem::Local(song)],
            okp_core::playlist::QueueInsertMode::Append,
        );
        player.set_private(false);
        player.close();
        let saved = fs::read_to_string(document).unwrap();
        assert!(!saved.contains("private.wav"));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_played_over_the_waiting_film_does_not_cost_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        player.close();

        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn another_waiting_title_that_the_viewer_chose_plays_instead() {
    on_gtk_thread(|| {
        let films = vec![film(FILM, "A Night at Sea"), film(OTHER, "Another Night")];
        let server = Server::start(films);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let profile = player.library.playlist_profile.borrow().clone().unwrap();
        let row = |id: &str| {
            let reference = okp_core::queue_resume::JellyfinRef {
                profile: profile.clone(),
                item: id.parse().unwrap(),
                edition: "edit1".to_owned(),
            };
            PlaylistItem::Url(reference.unavailable_row())
        };
        let rows = vec![row(FILM), row(OTHER)];
        let list = okp_core::playlist::Playlist::from_items(rows.clone(), Some(&rows[0]), false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        server.host.away.store(true, Ordering::SeqCst);
        crate::queue_resume::wait_for_account(&player.state, rows[0].clone(), 50.0);
        player.settle();
        server.host.away.store(false, Ordering::SeqCst);
        crate::playlist_ops::jump_playlist_index(&player.state, 1);
        player.settle();
        assert_eq!(
            player.library.playing_item(&player.stream()).as_deref(),
            Some(OTHER)
        );
        assert_eq!(
            player.state.borrow().playlist.list().current_index(),
            Some(1)
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_failed_batch_retries_the_waiting_title_the_viewer_chose() {
    on_gtk_thread(|| {
        for can_retry in [true, false] {
            let server = Server::start(vec![film(FILM, "First"), film(OTHER, "Second")]);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let profile = player.library.playlist_profile.borrow().clone().unwrap();
            let rows = [FILM, OTHER].map(|id| {
                let reference = okp_core::queue_resume::JellyfinRef {
                    profile: profile.clone(),
                    item: id.parse().unwrap(),
                    edition: "edit1".to_owned(),
                };
                PlaylistItem::Url(reference.unavailable_row())
            });
            let list =
                okp_core::playlist::Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            player.state.borrow_mut().playlist = SessionPlaylist::from(list);
            server.host.away.store(true, Ordering::SeqCst);
            crate::queue_resume::wait_for_account(&player.state, rows[0].clone(), 50.0);
            player.settle();
            server.host.away.store(false, Ordering::SeqCst);
            *server.host.refused_saved_ids.lock().unwrap() = if can_retry {
                vec![FILM, OTHER]
            } else {
                vec![OTHER]
            };
            let before = server.host.lines.lock().unwrap().len();
            player.click_the_title();
            player.settle();
            let lookups = server.host.lines.lock().unwrap()[before..]
                .iter()
                .filter(|line| line.contains("fields=MediaSources") && line.contains("ids="))
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(lookups.len(), 2, "{lookups:?}");
            assert!(lookups[0].contains(FILM) && lookups[0].contains(OTHER));
            assert!(
                lookups[1].contains(OTHER) && !lookups[1].contains(FILM),
                "{lookups:?}"
            );
            let current = player.state.borrow().playlist.list().current_index();
            assert_eq!(current, Some(usize::from(can_retry)));
            assert!(player.state.borrow().title_asked.is_none());
            if can_retry {
                assert_eq!(
                    player.library.playing_item(&player.stream()).as_deref(),
                    Some(OTHER)
                );
            } else {
                assert!(player.card().contains("Retry later"));
            }
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_later_title_and_a_parked_one_keep_their_places_at_a_sign_out() {
    on_gtk_thread(|| {
        let films = vec![film(FILM, "A Night at Sea"), film(OTHER, "Another Night")];
        let server = Server::start(films);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let profile = player.library.playlist_profile.borrow().clone().unwrap();
        let row = |id: &str| {
            let reference = okp_core::queue_resume::JellyfinRef {
                profile: profile.clone(),
                item: id.parse().unwrap(),
                edition: "edit1".to_owned(),
            };
            PlaylistItem::Url(reference.unavailable_row())
        };
        let rows = vec![row(FILM), row(OTHER)];
        let list = okp_core::playlist::Playlist::from_items(rows.clone(), Some(&rows[0]), false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        let video = MediaLane::Video;
        player.state.borrow_mut().lanes.started(video, None);
        crate::queue_resume::wait_for_account(&player.state, rows[0].clone(), 50.0);
        player.settle();
        player.until("the first one is back", || player.paused_at(50.0));

        // On to the second one, up to 40 seconds.
        assert!(crate::playlist_ops::navigate_playlist(&player.state, 1));
        player.until("the second one plays: nobody has paused", || {
            let playback = player.playback();
            !playback.paused
                && playback
                    .time_pos
                    .is_some_and(|time| time > 0.1 && time < 10.0)
        });
        crate::playback::toggle_play_pause(&player.state); // the viewer does
        crate::playback::seek_absolute(&player.state, 40.0);
        player.until("it is at 40 seconds", || player.paused_at(40.0));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        poll_queue_resume(&player.state);

        // It has not been in front of a restored queue before.
        player.library.sign_out();
        player.settle();
        player.sign_in(&server);
        player.until("the second one is back", || player.paused_at(40.0));
        // The viewer had paused it, and that is still their pause: what follows does not end it.
        assert!(!player.state.borrow().history.is_held());

        // A song over it, then the viewer signs out and goes back.
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.library.sign_out();
        player.settle();
        player.return_to_film();
        player.settle();
        assert!(player.card().starts_with("Sign in to Jellyfin"));
        assert_eq!(player.state.borrow().playlist.list().len(), 2);
        player.sign_in(&server);
        player.until("it is back again", || player.paused_at(40.0));
        assert!(
            !player.state.borrow().history.is_held(),
            "the viewer's pause"
        );
        assert_eq!(
            player.library.playing_item(&player.stream()).as_deref(),
            Some(OTHER)
        );
    });
}

/// #1660: the film was played, and breaks off. Retry is no return of the last start.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_of_a_restored_film_plays_when_it_has_played() {
    on_gtk_thread(|| {
        for (played, tries) in [(true, 1), (true, 3), (false, 1)] {
            let server = server();
            let folder = tempfile::tempdir().unwrap();
            let (player, left) = Player::returned(&server, folder.path());
            if played {
                crate::playback::toggle_play_pause(&player.state);
                player.until("it plays", || !player.playback().paused);
                player.poll();
                assert!(!player.state.borrow().history.awaiting_play());
            }
            let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
            crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
            // The engine tells that a moment later, and Retry goes by what it has told.
            player.until("the pause ends with what waited", || {
                !player.playback().paused
            });
            for _ in 1..tries {
                // The server is still away.
                crate::playlist_ops::retry_failed_media(&player.state);
                let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
                let state = &player.state;
                crate::playlist_ops::apply_endfile_error(state, -13, entry, Some(&path), &[]);
            }
            crate::playlist_ops::retry_failed_media(&player.state);
            player.until("it is back", || {
                let playback = player.playback();
                let at = |time: f64| (time - left).abs() < 5.0;
                playback.paused != played && playback.time_pos.is_some_and(at)
            });
            player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            player.poll();
            assert_eq!(player.state.borrow().history.is_held(), !played);
        }
    });
}

/// #1660: a restored Jellyfin film played and broke off; toggling a private session must not start
/// it by itself.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn switching_private_session_off_leaves_failed_restored_film_on_its_card() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, _left) = Player::returned(&server, folder.path());
        crate::playback::toggle_play_pause(&player.state);
        player.until("it plays", || !player.playback().paused);
        player.poll();
        assert!(!player.state.borrow().history.awaiting_play());

        let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
        crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );

        player.set_private(true);
        player.set_private(false);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed,
            "switching a private session off must not start a failed film by itself"
        );
    });
}

/// #1660: Play pressed while a restored film is still loading must survive a load failure so Retry
/// brings the film back playing.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_plays_after_play_was_pressed_while_restored_film_was_loading() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
        assert!(player.state.borrow().history.awaiting_play());
        assert!(player.state.borrow().history.is_held());

        // Play while still loading: refresh reports Opening, not Playing.
        crate::playback::toggle_play_pause(&player.state);
        player.until("engine unpaused", || !player.playback().paused);
        player.poll();

        let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
        player.state.borrow().mpv.as_ref().unwrap().stop().unwrap();
        player.until("engine idle after failure", || {
            player.playback().time_pos.is_none()
        });
        crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );

        crate::playlist_ops::retry_failed_media(&player.state);
        player.until("it is back at its place", || {
            let playback = player.playback();
            let at = |time: f64| (time - left).abs() < 5.0;
            playback.time_pos.is_some_and(at)
        });
        assert!(
            !player.playback().paused && !player.state.borrow().history.is_held(),
            "Retry must bring the film back playing after Play was pressed while loading"
        );
    });
}

/// #1660: a double-click that immediately takes Play back while a restored film is still loading
/// must leave Retry paused after a load failure, even before libmpv echoes the first unpause.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_stays_paused_after_double_click_takes_play_back_while_loading() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
        assert!(player.state.borrow().history.awaiting_play());
        assert!(player.state.borrow().history.is_held());

        // First click starts Play; second click immediately cancels it before mpv echoes unpause.
        assert!(crate::playback::click_on_the_picture(&player.state));
        assert!(crate::playback::take_play_back(&player.state, true, true));

        let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
        player.state.borrow().mpv.as_ref().unwrap().stop().unwrap();
        player.until("engine idle after failure", || {
            player.playback().time_pos.is_none()
        });
        crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );

        crate::playlist_ops::retry_failed_media(&player.state);
        player.until("it is back at its place", || {
            let playback = player.playback();
            let at = |time: f64| (time - left).abs() < 5.0;
            playback.time_pos.is_some_and(at)
        });
        assert!(
            player.playback().paused,
            "Retry must stay paused after a double-click took Play back while loading"
        );
    });
}

/// #1660: Play while loading followed by two consecutive load failures must still play on the
/// second Retry even though `source_generation` advanced on the first Retry.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_plays_after_second_failure_following_play_while_loading() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;

        crate::playback::toggle_play_pause(&player.state);
        player.until("engine unpaused", || !player.playback().paused);
        player.poll();

        for _ in 0..2 {
            let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
            player.state.borrow().mpv.as_ref().unwrap().stop().unwrap();
            player.until("engine idle after failure", || {
                player.playback().time_pos.is_none()
            });
            crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
            assert_eq!(
                player.state.borrow().media_load_state,
                network_media::MediaLoadState::Failed
            );
            crate::playlist_ops::retry_failed_media(&player.state);
        }

        player.until("it is back at its place", || {
            let playback = player.playback();
            let at = |time: f64| (time - left).abs() < 5.0;
            playback.time_pos.is_some_and(at)
        });
        assert!(
            !player.playback().paused && !player.state.borrow().history.is_held(),
            "second Retry must still play after Play while loading and a failed first Retry"
        );
    });
}

/// #1660: Play while loading cancelled by an MPRIS/phone Pause before libmpv echoes unpause must
/// leave Retry paused after a load failure.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_stays_paused_after_mpris_pause_cancels_play_while_loading() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
        assert!(player.state.borrow().history.awaiting_play());
        assert!(player.state.borrow().history.is_held());

        // Play while loading, then immediate MPRIS/phone Pause while observed_playback_state is
        // still paused (takes the `else if paused` branch in `mpris::set_playback_paused`).
        crate::playback::toggle_play_pause(&player.state);
        crate::mpris::set_playback_paused(&player.state, true);

        let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
        player.state.borrow().mpv.as_ref().unwrap().stop().unwrap();
        player.until("engine idle after failure", || {
            player.playback().time_pos.is_none()
        });
        crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );

        crate::playlist_ops::retry_failed_media(&player.state);
        player.until("it is back at its place", || {
            let playback = player.playback();
            let at = |time: f64| (time - left).abs() < 5.0;
            playback.time_pos.is_some_and(at)
        });
        assert!(
            player.playback().paused,
            "Retry must stay paused after MPRIS/phone Pause cancelled Play while loading"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_preserves_play_requested_before_a_restored_jellyfin_film_failed_to_load() {
    on_gtk_thread(|| {
        for play in [true, false] {
            let server = server();
            let folder = tempfile::tempdir().unwrap();
            let left = Player::watched(&server, folder.path());
            let player = Player::plain_start(folder.path());
            player.shows_the_film();
            player.sign_in(&server);
            player.until("the film is back at its place", || player.paused_at(left));
            assert_eq!(
                player.state.borrow().media_load_state,
                network_media::MediaLoadState::Loading
            );
            if play {
                crate::playback::toggle_play_pause(&player.state);
                player.until("engine unpaused", || !player.playback().paused);
            }
            player.poll();
            assert!(
                player.state.borrow().history.awaiting_play(),
                "no Playing report yet"
            );

            let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
            player.state.borrow().mpv.as_ref().unwrap().stop().unwrap();
            player.until("engine idle after failure", || {
                player.playback().time_pos.is_none()
            });
            crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
            assert!(crate::queue_resume::title_waits(&player.state.borrow()));

            player.play_song("song.wav");
            player.until("the song plays", || {
                player.playback().time_pos.is_some_and(|time| time < 30.0)
                    && !player.playback().paused
            });
            player.return_to_film();
            player.settle();
            player.until("the film is back at its place", || {
                player
                    .playback()
                    .time_pos
                    .is_some_and(|time| (time - left).abs() < 5.0)
            });
            assert_eq!(
                player.playback().paused,
                !play,
                "Play while loading: {play}"
            );
        }
    });
}

/// #1660: a restored Jellyfin film that already played and broke off must come back unpaused from
/// under a song, and Next after it must play as well.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn failed_restored_jellyfin_film_returns_unpaused_from_under_a_song() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        crate::playback::toggle_play_pause(&player.state);
        player.until("it plays", || !player.playback().paused);
        player.poll();
        assert!(!player.state.borrow().history.awaiting_play());

        let (path, entry) = (player.stream(), player.state.borrow().current_engine_entry);
        crate::playlist_ops::apply_endfile_error(&player.state, -13, entry, Some(&path), &[]);
        assert_eq!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );

        player.play_song("song.wav");
        player.until("the song plays", || {
            player.playback().time_pos.is_some_and(|time| time < 30.0) && !player.playback().paused
        });
        player.return_to_film();
        player.settle();
        player.until("the film is back at its place", || {
            let playback = player.playback();
            playback
                .time_pos
                .is_some_and(|time| (time - left).abs() < 5.0)
        });
        assert!(
            !player.playback().paused,
            "a restored Jellyfin film that broke off must not come back paused from under a song"
        );
        assert!(crate::playlist_ops::navigate_playlist(&player.state, 1));
        player.until("next plays", || {
            let playback = player.playback();
            playback.time_pos.is_some_and(|time| time < 10.0)
        });
        assert!(
            !player.playback().paused,
            "Next after a returned film must not open paused"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_is_watched_of_a_restored_film_is_its_place_in_the_library() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        // Shown paused: nothing was watched.
        let stream = player.stream();
        let paused = Playhead::new(Some(left), Some(LENGTH), false);
        player.library.follow_playback(Some(&stream), paused, false);
        assert_eq!(player.library.viewing.followed(), None);

        player.poll_at(left);
        player.poll_at(100.0);
        assert_eq!(player.library.viewing.followed(), Some(stream.clone()));
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[(FILM, 100)]);

        // To its end: nothing to continue.
        player.open(FILM);
        {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().set_paused(true).unwrap();
        }
        player.until("the film is at 100 seconds", || player.paused_at(100.0));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.close();
        let next = Player::plain_start(folder.path());
        next.shows_the_film();
        next.sign_in(&server);
        next.until("the film is back", || next.paused_at(100.0));
        next.poll_at(110.0);
        next.poll_at(LENGTH - 0.5);
        let stream = next.stream();
        next.library.reached_end(&stream);
        next.settle();
        next.poll_at(LENGTH);
        assert_eq!(next.library.viewing.followed(), None);
        next.continues(&[]);
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_film_comes_back_also_after_the_content_policy_changed_over_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.open(FILM);
        player.until("the film plays at its place", || {
            player.playback().time_pos.is_some_and(|time| time > 60.2)
        });
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.library.set_show_adult(true);
        player.settle();
        player.close();
        let next = Player::plain_start(folder.path());
        next.shows_the_film();
        next.sign_in(&server);
        next.until("the film is back", || {
            next.playback().time_pos.is_some_and(|time| time > 60.0)
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_parked_film_tells_the_next_account_nothing() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, _) = Player::returned(&server, folder.path());
        player.play_song("song.wav");
        let title = || {
            let state = player.state.borrow();
            crate::music_lane::parked_summary(&state).map(|(_, title, _)| title)
        };
        assert_eq!(title().as_deref(), Some("A Night at Sea"));
        player.library.sign_out();
        player.settle();
        assert_eq!(title().as_deref(), Some("Jellyfin title"));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_leaves_history_takes_a_waiting_queue_under_a_song_along() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.play_song("song.wav");
        assert!(player.document().exists(), "it is only parked");
        let removed = PlaylistItem::Local(folder.path().join("next.wav"));
        crate::queue_resume::forget_source(&mut player.state.borrow_mut(), &removed);
        assert!(!player.document().exists());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_sign_in_during_a_private_session_keeps_the_films_after_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.set_private(true);
        player.sign_in(&server);
        assert!(player.library.playlist_profile.borrow().is_none());
        player.set_private(false);
        assert!(player.library.playlist_profile.borrow().is_some());
        player.open(FILM);
        assert!(player.library.viewing.followed().is_some());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_the_server_does_not_offer_now_is_kept_under_a_song_with_its_place() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let film = server.host.items.lock().unwrap().remove(0);
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.shows_the_film();
        player.settle();
        assert!(player.card().contains("does not offer this title now"));
        player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        player.close();

        server.host.items.lock().unwrap().push(film);
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_of_a_film_the_server_does_not_offer_now_costs_no_place() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let film = server.host.items.lock().unwrap().remove(0);
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.away.store(true, Ordering::SeqCst);
        player.shows_the_film();
        player.settle();
        assert!(player.card().contains("Retry later"));
        server.host.away.store(false, Ordering::SeqCst);
        crate::playlist_ops::retry_failed_media(&player.state);
        player.settle();
        assert!(player.card().contains("does not offer this title now"));
        // Once more, now that the row is answered.
        crate::playlist_ops::retry_failed_media(&player.state);
        player.settle();
        player.close();

        server.host.items.lock().unwrap().push(film);
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_the_server_refuses_to_describe_is_asked_for_once() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        // Its edition was replaced meanwhile.
        server.change(FILM, |film| film["Unplayable"] = true.into());
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            let asks = lines.iter().filter(|line| line.contains("PlaybackInfo"));
            asks.count()
        };
        let before = asked();
        for step in 0..5 {
            player.poll_at(left + f64::from(step));
        }
        assert_eq!(asked(), before + 1);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_was_watched_in_a_private_session_is_no_place_after_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        let stream = player.stream();
        let playing = |at: f64| Playhead::new(Some(at), Some(LENGTH), true);
        player.set_private(true);
        let library = &player.library;
        library.follow_playback(Some(&stream), playing(left + 30.0), true);
        player.set_private(false);
        library.follow_playback(Some(&stream), playing(left + 40.0), false);
        assert_eq!(library.viewing.followed(), None);

        // The player had nothing open for a moment. That is not the viewer's doing.
        library.follow_playback(None, None, false);
        library.follow_playback(Some(&stream), playing(left + 50.0), false);
        assert_eq!(library.viewing.followed(), None);

        // The viewer goes to the next one, and the queue comes round to it. It starts at no private
        // place, and the queue is still the one of that session (#1621).
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 1));
        let repeat = okp_core::playlist::RepeatMode::All;
        player.state.borrow_mut().playlist.set_repeat(repeat);
        assert!(crate::playlist_ops::advance_playlist_on_eof(&player.state));
        assert_eq!(player.stream(), stream);
        let start = player.state.borrow().pending_resume;
        assert!(start.is_none_or(|start| start.target.seconds < left + 1.0));
        library.follow_playback(Some(&stream), playing(left), false);
        assert_eq!(library.viewing.followed(), None);
        player.settle();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_was_only_shown_in_a_private_session_is_followed_after_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        let stream = player.stream();
        player.set_private(true);
        let paused = Playhead::new(Some(left), Some(LENGTH), false);
        player.library.follow_playback(Some(&stream), paused, true);
        player.set_private(false);
        player.poll_at(left);
        assert_eq!(player.library.viewing.followed(), Some(stream));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_works_after_the_server_was_away_as_a_private_session_ended() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        let waiting = player.shows_the_film();
        player.set_private(true);
        player.sign_in(&server);
        server.host.away.store(true, Ordering::SeqCst);
        player.set_private(false);
        assert!(player.card().contains("Your place is kept"));
        assert!(player.library.playlist_profile.borrow().is_none());

        server.host.away.store(false, Ordering::SeqCst);
        crate::playlist_ops::load_media_url(&player.state, waiting);
        player.settle();
        player.until("Retry brings the film back", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_counts_also_when_the_viewer_went_to_another_page() {
    on_gtk_thread(|| {
        let server = server();
        server.host.library.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let movies = "00000000000000000000000000000901";
        for enabled in [true, false] {
            player.library.set_show_adult(enabled);
            player.library.open_root(movies); // before the answer
            player.library.model.borrow_mut().home_movies = Vec::new();
            player.settle();
            assert!(player.library.viewing_writable.get(), "places are kept");
            assert!(!player.library.policy_owed.get());
            let model = player.library.model.borrow();
            let titles: Vec<_> = model.path.iter().map(|folder| &*folder.title).collect();
            assert_eq!(titles, ["Movies"], "the page is the viewer's");
        }
        player.open(FILM);
        player.poll_at(61.0);
        assert!(player.library.viewing.followed().is_some());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_queue_under_a_song_outlives_a_private_session() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        player.set_private(true);
        player.set_private(false);
        player.play_song("another.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.close();

        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_queue_that_was_replaced_over_a_song_does_not_come_back() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        assert!(player.document().exists(), "it is only parked");
        player.open_local("other.mkv");
        assert!(!player.document().exists());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_the_server_does_not_offer_now_outlives_a_private_session() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let left = Player::watched(&server, folder.path());
        let film = server.host.items.lock().unwrap().remove(0);
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.shows_the_film();
        player.settle();
        assert!(player.card().contains("does not offer this title now"));
        player.set_private(true);
        player.set_private(false);
        player.close();

        server.host.items.lock().unwrap().push(film);
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        player.until("the film is back at its place", || player.paused_at(left));
    });
}

impl Player {
    /// A song over the film, which then comes back.
    fn song_and_back(&self, meanwhile: impl FnOnce()) {
        // One that is still at 0:00 would begin anew when it comes back.
        self.until("the film is under way", || {
            self.playback().time_pos.is_some_and(|time| time > 0.0)
        });
        self.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        self.poll();
        self.play_song("song.wav");
        self.until("the song plays", || {
            self.playback().time_pos.is_some_and(|time| time < 30.0) && !self.playback().paused
        });
        self.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        self.poll();
        meanwhile();
        self.return_to_film();
        self.settle();
        assert!(okp_core::jellyfin::is_direct_play(&self.stream()));
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_film_that_comes_back_from_under_a_song_is_not_followed() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.set_private(true);
        player.poll_at(left + 30.0);
        player.song_and_back(|| player.set_private(false));
        player.poll_at(left + 40.0);
        assert_eq!(player.library.viewing.followed(), None);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_library_film_is_followed_only_once_it_is_opened_anew() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.set_private(true);
        let first = player.open(FILM);
        player.poll_at(100.0);
        player.song_and_back(|| player.set_private(false));
        assert_ne!(player.stream(), first, "an address opens once");
        player.poll_at(110.0);
        assert_eq!(player.library.viewing.followed(), None);

        let anew = player.open(FILM);
        player.poll_at(61.0);
        assert_eq!(player.library.viewing.followed(), Some(anew));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn neither_a_private_nor_a_cleared_place_comes_back_with_a_new_address() {
    on_gtk_thread(|| {
        for cleared in [false, true] {
            let server = server();
            let folder = tempfile::tempdir().unwrap();
            let (player, left) = Player::returned(&server, folder.path());
            let first = player.stream();
            if cleared {
                player.poll_at(left);
                assert_eq!(player.library.viewing.followed(), Some(first.clone()));
                player.clear_history();
                player.settle();
            } else {
                player.set_private(true);
                player.poll_at(left);
                player.set_private(false);
            }
            player.library.set_show_adult(true);
            player.settle();
            assert_ne!(player.stream(), first, "the core withdrew that address");
            player.until("the film is back", || player.paused_at(left));
            player.poll_at(left + 1.0);
            assert_eq!(player.library.viewing.followed(), None, "{cleared}");
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_chosen_before_the_policy_was_answered_opens_after_it() {
    on_gtk_thread(|| {
        let server = server();
        server.host.library.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.set_show_adult(true);
        // As "Library" beside the films on Home does it.
        player.library.open_collection("movies");
        player.library.shown();
        player.settle();
        let model = player.library.model.borrow();
        let titles: Vec<_> = model.path.iter().map(|folder| &*folder.title).collect();
        assert_eq!(titles, ["Movies"]);
        drop(model);
        assert!(!player.library.policy_owed.get());

        // A later choice wins.
        player.library.set_show_adult(false);
        player.library.open_collection("movies");
        player.library.open_root("");
        player.settle();
        player.library.shown();
        player.settle();
        assert!(player.library.model.borrow().path.is_empty());
    });
}

impl Player {
    fn clear_history(&self) {
        crate::playback::clear_history_state(&mut self.state.borrow_mut()).unwrap();
        self.settle();
    }

    /// No film of the account has a place on this computer.
    fn keeps_no_place(&self) {
        for entry in fs::read_dir(&self.folder).unwrap().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("jellyfin-viewing")
            {
                let book: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
                assert_eq!(book["marks"], json!([]));
            }
        }
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_cleared_place_is_not_written_again_by_a_film_the_player_brings_back() {
    on_gtk_thread(|| {
        let server = server();
        // Shown paused at the clearing.
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.clear_history();
        player.poll_at(left);
        player.poll_at(left + 1.0);
        player.keeps_no_place();
        // Its turn comes again in Up Next: it begins at its start, and is kept.
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 1));
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 0));
        assert!(player.state.borrow().pending_resume.is_none());
        player.poll_at(5.0);
        assert_eq!(player.library.viewing.followed(), Some(player.stream()));
        player.library.follow_playback(None, None, false); // it is closed
        player.settle();
        player.continues(&[(FILM, 5)]);

        // Under a song, from the library.
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.open(FILM);
        player.poll_at(100.0);
        player.song_and_back(|| player.clear_history());
        player.poll_at(101.0);
        player.poll_at(102.0);
        player.keeps_no_place();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_title_that_waits_begins_at_its_start_once_the_history_was_cleared() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.clear_history();
        player.sign_in(&server);
        player.until("the film is back at its start", || player.paused_at(0.0));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll_at(3.0);
        assert!(player.library.viewing.followed().is_some());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_history_cleared_in_a_private_session_stays_cleared_after_it() {
    on_gtk_thread(|| {
        let server = server();
        for song in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            Player::watched(&server, folder.path());
            let player = Player::plain_start(folder.path());
            player.shows_the_film();
            if song {
                player.play_song("song.wav");
                player.poll();
            }
            player.set_private(true);
            player.clear_history();
            player.set_private(false);
            if song {
                player.return_to_film();
            }
            let document = player.document();
            player.close();
            assert!(!document.exists(), "{song}");
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_place_that_was_only_sought_in_a_private_session_is_not_kept() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        let stream = player.stream();
        player.set_private(true);
        for at in [left, left + 30.0] {
            let paused = Playhead::new(Some(at), Some(LENGTH), false);
            player.library.follow_playback(Some(&stream), paused, true);
        }
        player.set_private(false);
        player.poll_at(left + 30.0);
        assert_eq!(player.library.viewing.followed(), None);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_opens_while_the_history_is_cleared_starts_over_and_is_kept() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.slow.store(true, Ordering::SeqCst);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        crate::playback::clear_history_state(&mut player.state.borrow_mut()).unwrap();
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        player.until("the film plays from its start", || {
            player.playback().time_pos.is_some_and(|time| time < 30.0)
        });
        player.poll_at(4.0);
        assert!(player.library.viewing.followed().is_some());
        player.library.follow_playback(None, None, false);
        player.settle();
        player.continues(&[(FILM, 4)]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_film_that_was_only_paused_in_a_private_session_is_followed_after_it() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.poll_at(100.0);
        player.set_private(true);
        let paused = Playhead::new(Some(100.0), Some(LENGTH), false);
        player.library.follow_playback(Some(&film), paused, true);
        assert_eq!(player.library.viewing.followed(), None);
        player.set_private(false);
        player.poll_at(110.0);
        assert_eq!(player.library.viewing.followed(), Some(film));
        player.library.follow_playback(None, None, false);
        player.settle();
        player.continues(&[(FILM, 110)]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_removed_from_history_in_a_private_session_does_not_cost_the_waiting_film() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        let song = player.play_song("song.wav");
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll();
        player.return_to_film();
        player.settle();
        player.set_private(true);
        let song = PlaylistItem::Local(song);
        crate::queue_resume::forget_source(&mut player.state.borrow_mut(), &song);
        player.set_private(false);
        let document = player.document();
        player.close();
        assert!(document.exists());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_film_that_starts_over_after_a_clearing_is_kept() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let (player, left) = Player::returned(&server, folder.path());
        player.set_private(true);
        player.poll_at(left + 30.0);
        player.library.sign_out();
        player.settle();
        player.clear_history();
        player.set_private(false);
        player.sign_in(&server);
        player.until("the film is back at its start", || player.paused_at(0.0));
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.poll_at(3.0);
        assert!(player.library.viewing.followed().is_some());
    });
}

/// #1606: "Show adult content" is switched on over a film of the library.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_film_keeps_its_place_when_the_content_policy_changes_over_it() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea")]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let stream = player.open(FILM);
        player.poll_at(20.0);
        player.library.set_show_adult(true);
        player.settle();
        assert_eq!(player.stream(), stream, "the film plays on");
        player.poll_at(80.0);
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[(FILM, 80)]);
        assert_eq!(player.told("Your place in this film"), 0);

        // The account does not see it under the next one.
        player.open(FILM);
        player.poll_at(90.0);
        let hidden = server.host.items.lock().unwrap().remove(0);
        player.library.set_show_adult(false);
        player.settle();
        assert_eq!(player.told("Your place in this film"), 0, "it was closed");
        server.host.items.lock().unwrap().push(hidden);
        player.library.show_overview();
        player.settle();
        player.continues(&[(FILM, 90)]);
        let stream = player.open(FILM);
        player.poll_at(95.0);
        let hidden = server.host.items.lock().unwrap().remove(0);
        player.library.set_show_adult(true);
        player.settle();
        player.poll_at(100.0);
        player.poll_at(110.0);
        assert_eq!(player.stream(), stream);
        assert_eq!(player.told("Your place in this film"), 1);
        assert_eq!(player.library.viewing.followed(), None);
        server.host.items.lock().unwrap().push(hidden);
        player.open_local("other.mkv");
        player.poll();
        player.library.show_overview();
        player.settle();
        player.continues(&[(FILM, 95)]);
        server.never_heard_of_playback();
    });
}

/// #1605: signed in during a private session, then one film of the library over another.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_opened_over_a_private_one_has_its_place_after_the_session() {
    on_gtk_thread(|| {
        // The viewer chooses before the player noticed that the session is over, or after it.
        // Or while the policy that was asked for in the session is still on its way.
        for (noticed, late) in [(false, false), (true, false), (false, true)] {
            let films = vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")];
            let server = Server::start(films);
            let folder = tempfile::tempdir().unwrap();
            Player::start(&server, folder.path()).leave_at(OTHER, 50.0);

            let player = Player::plain_start(folder.path());
            if late {
                player.sign_in(&server); // the public policy is in force until the switch below
            }
            player.set_private(true);
            if !late {
                player.sign_in(&server);
            }
            let private = player.open(FILM);
            player.poll_at(70.0);
            if late {
                player.library.set_show_adult(true);
            }
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            if noticed {
                player.poll_at(75.0);
                player.poll_at(80.0);
                assert_eq!(player.stream(), private, "it plays on");
                assert_eq!(player.library.viewing.followed(), None);
            }
            player.open(OTHER);
            let opened = Instant::now();
            player.until("it starts at its place", || {
                player.playback().time_pos.is_some_and(|time| time >= 50.0)
            });
            assert!(opened.elapsed().as_secs() < 40, "it played up to there");
            player.poll_at(60.0);
            player.open_local("other.mkv");
            player.poll();
            // Nothing of the film of the private session.
            player.continues(&[(OTHER, 60)]);
            server.never_heard_of_playback();
        }
    });
}

/// #1605: what the public policy does not allow is neither opened nor named.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_the_public_policy_hides_is_not_opened_over_a_private_one() {
    on_gtk_thread(|| {
        let films = vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")];
        let server = Server::start(films);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.set_private(true);
        player.sign_in(&server);
        let private = player.open(FILM);
        player.poll_at(70.0);
        server.change(OTHER, |item| item["Tags"] = json!(["Adult"]));
        crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
        player.open(OTHER);
        assert_eq!(player.stream(), private, "the open film stays");
        assert_eq!(player.told("This title is not in"), 1);
        let toasts = player.toasts.borrow();
        assert!(toasts.iter().all(|toast| !toast.contains("Harbour")));
        player.keeps_no_place();
    });
}

/// #1606: the server was away as the policy was switched. The film plays on, and its place is kept
/// once the policy gets through, without closing the film for that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_that_did_not_get_through_is_sent_again_over_the_film() {
    on_gtk_thread(|| {
        for by_itself in [false, true] {
            let server = Server::start(vec![film(FILM, "A Night at Sea")]);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let stream = player.open(FILM);
            player.is_on_screen(&stream);
            player.poll_at(20.0);
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            player.poll_at(30.0);
            server.host.away.store(false, Ordering::SeqCst);
            assert!(player.library.policy_owed.get());
            if by_itself {
                player.poll_at(40.0);
                assert!(player.library.policy_owed.get(), "not at every poll");
                let long_ago = Instant::now().checked_sub(Duration::from_secs(31));
                player.library.policy_failed.set(long_ago);
                player.poll_at(41.0);
            } else {
                player.library.shown();
                player.settle();
            }
            assert!(!player.library.policy_owed.get());
            assert_eq!(player.stream(), stream, "the film plays on");
            player.poll_at(80.0);
            player.open_local("other.mkv");
            player.poll();
            player.continues(&[(FILM, 80)]);
        }
    });
}

impl Player {
    /// The engine has opened `stream`, and it plays.
    fn is_on_screen(&self, stream: &str) {
        self.until("it is on screen", || {
            self.state.borrow().current_url.as_deref() == Some(stream)
                && !okp_core::jellyfin::awaits_opening(stream)
                && self.playback().time_pos.is_some_and(|time| time > 0.0)
        });
    }

    /// Play the album of the music library. Returns the address of its song.
    fn play_album(&self) -> String {
        for parent in [MUSIC, ALBUM] {
            let page = json!({"action":"children","root":MUSIC,"parent":parent,"music":true});
            self.library.send(page, |_, reply| {
                assert!(reply["error"].is_null(), "{reply}");
            });
        }
        let ids = vec![SONG.to_owned()];
        self.library
            .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, false);
        self.settle();
        let song = self.stream();
        assert!(song.ends_with("/Music.audio"), "{song}");
        self.is_on_screen(&song);
        song
    }

    /// Signed in during a private session, which goes on.
    fn signed_in_private(server: &Server, folder: &Path) -> Self {
        let player = Self::plain_start(folder);
        player.set_private(true);
        player.sign_in(server);
        assert!(player.library.private_policy.get());
        player
    }
}

fn two_films_and_an_album() -> Server {
    let films = vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")];
    let server = Server::start(films);
    server.host.music.store(true, Ordering::SeqCst);
    server
}

/// #1618: the policy waits for an album under a film as for a song in front.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_under_a_film_plays_again_after_the_private_session() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::signed_in_private(&server, folder.path());
        let song = player.play_album();
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.set_private(false);
        player.poll_at(21.0);
        player.poll_at(22.0);
        assert_eq!(player.told("Your place in this film"), 0, "it was private");
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        player.return_to_film(); // the pill
        player.settle();
        player.is_on_screen(&song);

        // The film under it comes back too, and does not cost the album that is private still.
        player.poll();
        player.return_to_film();
        player.settle();
        let back = player.stream();
        assert_ne!(back, film);
        player.is_on_screen(&back);
        assert_eq!(player.library.playing_item(&back).as_deref(), Some(FILM));
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        player.return_to_film();
        player.settle();
        player.is_on_screen(&song);
    });
}

/// #1618: an album may be set aside for as long as the viewer likes. A film that needs the public
/// policy does not wait for it, and the pill does not offer what the policy has ended.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn another_film_does_not_wait_for_an_album_that_is_set_aside() {
    on_gtk_thread(|| {
        for under_a_film in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            Player::start(&server, folder.path()).leave_at(OTHER, 50.0);
            let player = Player::signed_in_private(&server, folder.path());
            player.play_album();
            if under_a_film {
                let film = player.open(FILM);
                player.is_on_screen(&film);
                player.poll_at(20.0);
            }
            player.set_private(false);
            for _ in 0..5 {
                player.poll();
            }
            assert!(player.library.private_policy.get(), "it waits");

            let opened = Instant::now();
            let other = player.open(OTHER);
            assert!(!player.library.private_policy.get());
            player.is_on_screen(&other);
            player.until("it starts at its place", || {
                player.playback().time_pos.is_some_and(|time| time >= 50.0)
            });
            assert!(opened.elapsed().as_secs() < 40, "it played up to there");
            assert_eq!(player.lanes(), (MediaLane::Video, None), "{under_a_film}");
            player.poll_at(60.0);
            player.open_local("other.mkv");
            player.poll();
            player.continues(&[(OTHER, 60)]);
        }
    });
}

/// #1618: a film that no shelf lists comes back from under a song, also when the policy is due.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_unlisted_film_under_a_song_comes_back_after_a_policy() {
    on_gtk_thread(|| {
        for lost in [false, true] {
            let mut old = film(FILM, "A Night at Sea");
            old["Unlisted"] = true.into();
            let server = Server::start(vec![old]);
            let folder = tempfile::tempdir().unwrap();
            let player = if lost {
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                player.set_private(true); // no shelf has it from the history either
                player
            } else {
                Player::signed_in_private(&server, folder.path())
            };
            let first = player.open(FILM);
            player.is_on_screen(&first);
            player.poll_at(70.0);
            player.set_private(false);
            player.poll();
            player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            player.play_song("song.wav");
            player.poll();
            if lost {
                server.host.away.store(true, Ordering::SeqCst);
                player.library.set_show_adult(true);
                player.settle();
                server.host.away.store(false, Ordering::SeqCst);
                assert!(player.library.policy_owed.get());
            } else {
                assert!(!player.library.private_policy.get(), "the policy is there");
            }
            player.return_to_film();
            player.settle();
            assert!(!player.library.policy_owed.get());
            let back = player.stream();
            assert_ne!(back, first);
            player.is_on_screen(&back);
            assert_eq!(player.told("Check the Jellyfin"), 0);
            assert_eq!(player.told("Could not reach"), 0);
        }
    });
}

/// #1618: the session ends between the click on a film and its picture.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_waits_for_a_film_that_is_on_its_way_to_the_screen() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::signed_in_private(&server, folder.path());
        let first = player.open(FILM);
        player.is_on_screen(&first);
        server.host.slow.store(true, Ordering::SeqCst);
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
        player.library.resume_queue(None);
        assert!(
            player.library.private_policy.get(),
            "`play` is not answered"
        );
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        let other = player.stream();
        assert_ne!(other, first);
        player.is_on_screen(&other);
        // Now it goes.
        player.poll_at(5.0);
        assert!(!player.library.private_policy.get());
        player.poll_at(6.0);
        player.poll_at(7.0);
        assert_eq!(player.stream(), other);
        // It was chosen in the private session, so there is no place to speak of (#1610).
        assert_eq!(player.told("Your place in this film"), 0);
    });
}

/// #1618: a public film, paused through a private session in which the content policy changed.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_viewer_is_told_that_a_private_policy_ended_the_following_of_a_paused_film() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        let paused = Playhead::new(Some(20.0), Some(LENGTH), false);
        player.set_private(true);
        player.library.follow_playback(Some(&film), paused, true);
        player.library.set_show_adult(true);
        player.settle();
        player.set_private(false);
        for at in [21.0, 22.0, 23.0] {
            player.poll_at(at);
        }
        assert_eq!(player.told("Your place in this film"), 1);
        assert_eq!(player.library.viewing.followed(), None);
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[(FILM, 20)]);

        // One that played in the private session is not mentioned.
        player.set_private(true);
        let film = player.open(OTHER);
        player.is_on_screen(&film);
        player.poll_at(30.0);
        player.library.set_show_adult(false); // closes it
        player.settle();
        let film = player.open(OTHER);
        player.is_on_screen(&film);
        player.poll_at(30.0);
        player.set_private(false);
        player.poll_at(40.0);
        player.poll_at(41.0);
        assert_eq!(player.told("Your place in this film"), 1);
    });
}

/// #1618: the policy is lost, and the film pauses through a private session after that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_lost_policy_is_sent_again_for_a_film_that_paused_through_a_private_session() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(true);
        player.settle();
        let paused = Playhead::new(Some(20.0), Some(LENGTH), false);
        player.set_private(true);
        player.library.follow_playback(Some(&film), paused, true);
        player.set_private(false);
        server.host.away.store(false, Ordering::SeqCst);
        assert!(player.library.policy_owed.get());
        assert_eq!(player.library.viewing.followed(), None);
        let long_ago = Instant::now().checked_sub(Duration::from_secs(31));
        player.library.policy_failed.set(long_ago);
        player.poll_at(40.0);
        assert!(!player.library.policy_owed.get());
        player.poll_at(80.0);
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[(FILM, 80)]);
    });
}

/// In a private session a film does not open in the edition its place was kept in.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_session_asks_for_no_kept_edition() {
    on_gtk_thread(|| {
        let mut two = film(FILM, "A Night at Sea");
        two["MediaSourceCount"] = 2.into();
        let server = Server::start(vec![two]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let second = Some("edit2".to_owned());
        player
            .library
            .open_video(FILM.to_owned(), second, VideoStart::Beginning, None);
        player.settle();
        player.poll_at(50.0);
        player.open_local("other.mkv");
        player.poll();
        let version = || {
            let playing = player.library.playing.borrow();
            playing.as_ref().unwrap().version.clone()
        };
        player.open(FILM);
        assert_eq!(version().as_deref(), Some("edit2"), "the kept one");
        player.set_private(true);
        player.open(FILM);
        assert_eq!(version().as_deref(), Some("edit1"), "the first of two");
    });
}

/// #1760: the sign-in is from before the session, so the core knows of it only from the window.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_chosen_in_a_private_session_opens_again_only_in_it() {
    use okp_core::jellyfin::opens_again;
    on_gtk_thread(|| {
        let media = matroska(60, "eng");
        let server = Server::start_with(vec![film(FILM, "One")], media);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let open = || {
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            player.stream()
        };
        let public = open();
        player.set_private(true);
        player.poll_at(1.0);
        let jump = || crate::playlist_ops::jump_playlist_index(&player.state, 0);
        assert!(jump());
        film_has_loaded(&player);
        let private = open();
        assert!(opens_again(&public) && opens_again(&private));
        player.set_private(false);
        assert!(opens_again(&public), "it was on the screen before");
        assert!(!opens_again(&private));
        assert_eq!(player.stream(), private);
        jump();
        player.settle();
        let state = player.state.borrow().media_load_state;
        assert_eq!(state, network_media::MediaLoadState::Failed);
    });
}

/// #1618: an album of the private session was played over a public film.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_public_film_keeps_its_place_when_it_returns_from_under_a_private_album() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.set_private(true);
        player.library.set_show_adult(true);
        player.settle();
        player.play_album();
        player.set_private(false);
        player.poll();
        assert!(player.library.private_policy.get(), "the song plays on");
        player.return_to_film();
        player.settle();
        let back = player.stream();
        assert_ne!(back, film);
        player.is_on_screen(&back);
        player.poll_at(30.0);
        player.poll_at(80.0);
        assert_eq!(player.told("Your place in this film"), 0);
        assert_eq!(player.lanes(), (MediaLane::Video, None));
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[(FILM, 80)]);
    });
}

/// #1618: the policy waits for an album, and the film over it opens after the private session. It
/// is a private one all the same (#1610), and the viewer hears nothing of its place.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_opens_over_a_private_album_as_the_session_ends_is_still_a_private_one() {
    on_gtk_thread(|| {
        for editions in [1, 2] {
            let server = two_films_and_an_album();
            server.change(FILM, |item| item["MediaSourceCount"] = editions.into());
            let folder = tempfile::tempdir().unwrap();
            let player = Player::signed_in_private(&server, folder.path());
            player.play_album();
            server.host.slow.store(true, Ordering::SeqCst);
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            player.library.resume_queue(None);
            server.host.slow.store(false, Ordering::SeqCst);
            player.settle();
            let film = player.stream();
            player.is_on_screen(&film);
            for at in [5.0, 6.0, 7.0] {
                player.poll_at(at);
            }
            assert_eq!(player.told("Your place in this film"), 0);
            assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        }
    });
}

/// #1618: the same for an album that is asked for as the session ends.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_waits_for_an_album_that_was_asked_for() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::signed_in_private(&server, folder.path());
        let song = player.play_album();
        player.open_local("other.mkv");
        player.poll();
        let ids = vec![SONG.to_owned()];
        player
            .library
            .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, false);
        player.state.borrow_mut().lanes.drop_parked(); // only the request holds the policy back
        crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
        player.library.resume_queue(None);
        assert!(player.library.private_policy.get());
        player.settle();
        assert_eq!(player.stream(), song);
        assert!(!okp_core::jellyfin::is_withdrawn_song(&song));
    });
}

/// #1618: the policy went ahead of a film that it hides, and has ended the album all the same.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_that_a_policy_ended_leaves_the_pill_also_when_no_film_opens() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::signed_in_private(&server, folder.path());
        player.play_album();
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.set_private(false);
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        server.change(OTHER, |item| item["Tags"] = json!(["Adult"]));
        assert_eq!(player.open(OTHER), film, "the open film stays");
        assert_eq!(player.lanes(), (MediaLane::Video, None));
    });
}

/// #1618: a player whose engine never opens the film: its address waits, and the policy with it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_does_not_take_back_an_address_the_engine_has_not_opened() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
            history: history::HistoryStore::open_test(folder.path().join("history.json")),
            ..PlayerState::default()
        }));
        let library = LibrarySurface::new(Rc::clone(&state));
        let player = Player::signed_out(folder.path(), state, library);
        player.set_private(true);
        player.sign_in(&server);
        let film = player.open(FILM);
        player.set_private(false);
        player.poll();
        assert!(player.library.private_policy.get());
        assert!(okp_core::jellyfin::awaits_opening(&film));
    });
}

/// The YouTube video that the last start was closed in, 77 seconds in, with a file after it.
fn a_video_waits_in(folder: &Path) -> Vec<PlaylistItem> {
    let next = folder.join("next.wav");
    fs::write(&next, wav(5)).unwrap();
    let rows = vec![
        PlaylistItem::Url("https://www.youtube.com/watch?v=SameVideo01".to_owned()),
        PlaylistItem::Local(next),
    ];
    let list = okp_core::playlist::Playlist::from_items(rows.clone(), Some(&rows[0]), false);
    let queue = okp_core::queue_resume::ResumeQueue::capture(&list, 77.0).unwrap();
    okp_core::queue_resume::prepare_in(folder, queue.slot(), &queue)
        .unwrap()
        .commit()
        .unwrap();
    rows
}

impl Player {
    fn the_video_waits(&self, rows: &[PlaylistItem]) {
        self.until("the video waits", || {
            poll_queue_resume(&self.state);
            crate::queue_resume::page_waits(&self.state.borrow())
        });
        let state = self.state.borrow();
        assert_eq!(state.playlist.list().items(), rows);
        assert_eq!(state.queue_resume.place_of(&rows[0]), Some(77.0));
    }

    fn is_unnamed(&self) -> bool {
        let state = self.state.borrow();
        state.remote.is_unnamed(state.source_generation)
    }
}

/// #1610: the private session is over before the server answers the click on a film.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_chosen_in_a_private_session_stays_private_when_it_opens_after_it() {
    on_gtk_thread(|| {
        for editions in [1, 2] {
            for signed_in_private in [false, true] {
                let mut item = film(FILM, "A Night at Sea");
                item["MediaSourceCount"] = editions.into();
                let server = Server::start(vec![item]);
                let folder = tempfile::tempdir().unwrap();
                Player::start(&server, folder.path()).leave_at(FILM, 50.0);
                let rows = a_video_waits_in(folder.path());
                let player = Player::plain_start(folder.path());
                player.the_video_waits(&rows);
                if !signed_in_private {
                    player.sign_in(&server);
                }
                player.set_private(true);
                if signed_in_private {
                    player.sign_in(&server);
                }

                server.host.slow.store(true, Ordering::SeqCst);
                player.library.play_home_movie(FILM.to_owned(), 50.0);
                // The answer is taken by the main loop, which has not run since.
                crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
                player.library.resume_queue(None);
                server.host.slow.store(false, Ordering::SeqCst);
                player.settle();
                let opened = player.stream();
                player.is_on_screen(&opened);
                assert!(player.playback().time_pos.unwrap() < 40.0, "a public place");
                poll_queue_resume(&player.state);
                for at in [20.0, 80.0, 90.0] {
                    player.poll_at(at);
                }
                assert_eq!(player.stream(), opened);
                assert_eq!(player.library.viewing.followed(), None);
                assert_eq!(player.told("Your place in this film"), 0);
                assert!(player.is_unnamed());
                server.never_heard_of_playback();

                // Closed, it leaves the video waiting as it was, now and at the next start.
                player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
                crate::playlist_ops::clear_loaded_media_state(&player.state);
                player.the_video_waits(&rows);
                player.close();
                let player = Player::plain_start(folder.path());
                player.the_video_waits(&rows);
                player.sign_in(&server);
                player.continues(&[(FILM, 50)]);

                // Chosen again without the session, it is a film like any other.
                let film = player.open(FILM);
                player.is_on_screen(&film);
                player.poll_at(70.0);
                player.poll_at(80.0);
                assert!(!player.is_unnamed());
                player.open_local("other.mkv");
                player.poll();
                player.continues(&[(FILM, 80)]);
            }
        }
    });
}

/// #1610: the window closes while the late film plays.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_late_private_film_is_not_what_the_next_start_brings_back() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let rows = a_video_waits_in(folder.path());
        let player = Player::plain_start(folder.path());
        player.the_video_waits(&rows);
        player.sign_in(&server);
        player.set_private(true);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.set_private(false);
        let film = player.stream();
        player.is_on_screen(&film);
        player.poll_at(30.0);
        player.close();
        assert!(!folder.path().join(DOCUMENT).exists());
        Player::plain_start(folder.path()).the_video_waits(&rows);
    });
}

/// #1650: the queue of the last start was never on screen. What a private session chose does not
/// cost it, also when the server answers after the session.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_late_private_choice_leaves_the_queue_that_nobody_has_seen() {
    on_gtk_thread(|| {
        for (album, private) in [(false, true), (true, true), (false, false), (true, false)] {
            let way = format!("album {album}, private {private}");
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let rows = ["first.wav", "second.wav"].map(|name| {
                let file = folder.path().join(name);
                fs::write(&file, wav(LENGTH as u32)).unwrap();
                PlaylistItem::Local(file)
            });
            let list =
                okp_core::playlist::Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            let queue = okp_core::queue_resume::ResumeQueue::capture(&list, 77.0).unwrap();
            okp_core::queue_resume::prepare_in(folder.path(), queue.slot(), &queue)
                .unwrap()
                .commit()
                .unwrap();
            let document = folder.path().join("queue-resume.json");
            assert!(document.exists());

            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            if private {
                player.set_private(true);
                poll_queue_resume(&player.state); // so it is not shown
            }
            if album {
                player.play_album(); // the client plays only what it has listed
                let ids = vec![SONG.to_owned()];
                player
                    .library
                    .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, false);
            } else {
                player.library.play_home_movie(FILM.to_owned(), 0.0);
            }
            assert_eq!(document.exists(), private || !album, "{way}: asked for");
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            player.settle();
            let opened = player.stream();
            assert_eq!(opened.ends_with("/Music.audio"), album, "{way}");
            assert_eq!(player.is_unnamed(), private, "{way}");
            assert_eq!(document.exists(), private, "{way}: a crash now");
            player.close();
            assert_eq!(document.exists(), private, "{way}: closed");
        }
    });
}

/// #1610: the late film is set aside for a song before it has come anywhere.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_late_private_film_that_was_set_aside_at_its_start_keeps_no_place() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.set_private(true);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.set_private(false);
        player.stream();
        player.play_song("song.wav");
        let parked = |state: &mut PlayerState| state.lanes.parked_mut().unwrap().position = 0.0;
        parked(&mut player.state.borrow_mut()); // however far the engine was
        player.return_to_film();
        player.settle();
        let back = player.stream();
        assert!(!okp_core::jellyfin::keeps_place(&back));
        player.is_on_screen(&back);
        player.poll_at(30.0);
        player.poll_at(40.0);
        assert_eq!(player.library.viewing.followed(), None);
    });
}

/// #1621: the first song of an album that was chosen in a private session.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_chosen_in_a_private_session_is_not_named_to_the_phone_after_it() {
    on_gtk_thread(|| {
        for private in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            player.open_local("other.mkv");
            player.poll();
            player.set_private(private);
            let ids = vec![SONG.to_owned()];
            player
                .library
                .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, false);
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            player.settle();
            assert!(player.stream().ends_with("/Music.audio"));
            assert_eq!(player.is_unnamed(), private);
        }
    });
}

/// #1621: the next film of a queue that a private session has played.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_next_film_of_a_private_queue_keeps_no_place_after_the_session() {
    on_gtk_thread(|| {
        for (private, ends_later) in [(true, false), (true, true), (false, false)] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let first = player.open(FILM);
            player.is_on_screen(&first);
            let next = Rc::new(RefCell::new(String::new()));
            let play = json!({"action":"play","id":OTHER,"lookup":true,"edition":""});
            let answered = Rc::clone(&next);
            player.library.send(play, move |_, reply| {
                *answered.borrow_mut() = reply["stream"].as_str().expect("an address").to_owned();
            });
            player.settle();
            let next = next.borrow().clone();
            {
                let mut state = player.state.borrow_mut();
                let current = state.playlist.list().current().cloned();
                let film = vec![PlaylistItem::Url(next.clone())];
                let queued = state
                    .playlist
                    .queue_direct_play_items(film, current.as_ref());
                assert!(matches!(queued, QueueOutcome::Queued(1)));
            }
            if private {
                player.set_private(true);
            }
            if !ends_later {
                player.set_private(false);
            }
            assert!(crate::playlist_ops::navigate_playlist(&player.state, 1));
            if ends_later {
                player.set_private(false);
            }
            assert_eq!(player.stream(), next);
            assert_eq!(okp_core::jellyfin::keeps_place(&next), !private);
        }
    });
}

/// The film is asked for and given in the private session, which ends while it still loads.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_film_that_still_loads_when_the_session_ends_keeps_no_place() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.set_private(true);
        // No poll has seen it play.
        let film = player.open(FILM);
        player.set_private(false);
        assert!(!okp_core::jellyfin::keeps_place(&film));
        player.is_on_screen(&film);
        player.poll_at(30.0);
        player.poll_at(40.0);
        assert_eq!(player.library.viewing.followed(), None);
        player.open_local("other.mkv");
        player.poll();
        player.continues(&[]);

        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(50.0);
        assert_eq!(player.library.viewing.followed(), Some(film));
    });
}

/// #1627: the player itself opens a film again after another content policy or sign-in.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_the_player_opens_again_is_as_private_as_it_was() {
    on_gtk_thread(|| {
        for (chosen_in_it, in_session) in [(true, false), (false, false), (false, true)] {
            let server = server();
            let folder = tempfile::tempdir().unwrap();
            let (player, _) = Player::returned(&server, folder.path());
            let first = player.stream();
            crate::playback::seek_absolute(&player.state, 0.0);
            player.until("it is at its start", || player.paused_at(0.0));
            // A place is followed only once it moves.
            let row = PlaylistItem::Url(first.clone());
            player.state.borrow_mut().queue_resume.restoring(row, 0.0);
            if chosen_in_it {
                // As a private session left it.
                okp_core::jellyfin::film_in_private(&first, 0.0, true);
                crate::playlist_ops::chosen_in_private(&mut player.state.borrow_mut());
            }
            if in_session {
                player.set_private(true);
            }
            player.library.set_show_adult(true);
            player.settle();
            if in_session {
                player.set_private(false);
            }
            assert_ne!(player.stream(), first, "the core withdrew that address");
            player.until("the film is back", || player.paused_at(0.0));
            assert_eq!(player.is_unnamed(), chosen_in_it);
            let keeps = okp_core::jellyfin::keeps_place(&player.stream());
            assert_eq!(keeps, !chosen_in_it);

            // Nor does the phone hear of it while it waits for a sign-in.
            player.library.sign_out();
            player.settle();
            assert!(player.card().starts_with("Sign in to Jellyfin"));
            assert_eq!(player.is_unnamed(), chosen_in_it);
        }
    });
}

/// #1633: the answer comes after the private session, and another album plays by then.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_added_in_a_private_session_does_not_land_in_a_public_queue_after_it() {
    on_gtk_thread(|| {
        for (private, another) in [(true, true), (true, false), (false, true)] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            player.play_song("first.wav");
            player.set_private(private);
            let ids = vec![SONG.to_owned()];
            player
                .library
                .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, true);
            // The answer is taken by the main loop, which has not run since.
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            if another {
                player.play_song("second.wav");
            }
            player.settle();
            let lands = !(private && another);
            let state = player.state.borrow();
            assert_eq!(state.playlist.list().len(), 1 + usize::from(lands));
            // In the queue of the session itself it is as private as the rest of that.
            assert_eq!(state.playlist.is_private(), private && !another);
            assert_eq!(
                player.told("The private session is over"),
                usize::from(!lands)
            );
        }
    });
}

/// #1658: the title was opened in a private session, and waits for its server after it. A second
/// session, in which nobody opens it, changes nothing about that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_private_session_does_not_name_a_waiting_title_of_the_first() {
    on_gtk_thread(|| {
        // What the viewer does around the second session.
        let meanwhile = [
            "nothing",
            "a song over it",
            "a file, and closes it",
            "a file, and then a song",
            "a longer queue under a song",
        ];
        for signs_out in [true, false] {
            for what in meanwhile {
                let case = format!("signs out: {signs_out}, {what}");
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                let profile = player.library.playlist_profile.borrow().clone().unwrap();
                let rows = [FILM, OTHER].map(|id| {
                    let reference = okp_core::queue_resume::JellyfinRef {
                        profile: profile.clone(),
                        item: id.parse().unwrap(),
                        edition: "edit1".to_owned(),
                    };
                    PlaylistItem::Url(reference.unavailable_row())
                });
                let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
                player.state.borrow_mut().playlist = SessionPlaylist::from(list);
                crate::queue_resume::wait_for_account(&player.state, rows[0].clone(), 0.0);
                player.settle();
                let shows = |id: &str| {
                    player.until("the title is open", || {
                        player.library.playing_item(&player.stream()).as_deref() == Some(id)
                            || okp_core::jellyfin::resume_pin(&player.stream())
                                .is_some_and(|(_, item, _)| item.simple().to_string() == id)
                                && okp_core::jellyfin::is_saved_playlist_stream(&player.stream())
                    });
                };
                shows(FILM);
                player.set_private(true);
                assert!(crate::playlist_ops::navigate_playlist(&player.state, 1));
                player.settle();
                shows(OTHER);
                player.set_private(false);
                let is_unnamed = |when: &str| {
                    let state = player.state.borrow();
                    let told = state.remote.is_unnamed(state.source_generation);
                    assert!(told, "{case}: the phone, {when}");
                    assert!(names_nothing(&state), "{case}: the desktop, {when}");
                    assert!(state.playlist.is_private(), "{case}: its queue, {when}");
                };
                is_unnamed("after the first session");

                if signs_out {
                    player.library.sign_out();
                } else {
                    server.host.away.store(true, Ordering::SeqCst);
                    player.library.set_show_adult(true);
                }
                player.settle();
                assert!(crate::queue_resume::title_waits(&player.state.borrow()));
                is_unnamed("as it waits");

                // As the poll of the window does. Only what is there is set aside.
                let play_a_song = || {
                    let shown = has_loaded_media(&player.state);
                    crate::music_lane::sync_loaded(&player.state, shown);
                    player.play_song("song.wav");
                    let parked = player.state.borrow().lanes.parked_lane();
                    parked == Some(MediaLane::Video)
                };
                if what == "a song over it" {
                    assert!(play_a_song(), "{case}");
                    assert!(player.state.borrow().remote.parks_unnamed(), "{case}");
                }
                player.set_private(true);
                if what.starts_with("a file") {
                    player.open_local("private.mkv");
                }
                if what.ends_with("closes it") {
                    crate::playlist_ops::clear_loaded_media_state(&player.state);
                }
                if what.ends_with("under a song") {
                    let more = PlaylistItem::Local(player.folder.join("song.wav"));
                    let queued = crate::playlist_ops::queue_playlist_items(
                        &player.state,
                        vec![more],
                        QueueInsertMode::Append,
                    );
                    assert!(matches!(queued, QueueOutcome::Queued(1)));
                    assert!(play_a_song(), "{case}");
                }
                player.set_private(false);
                if what.ends_with("then a song") {
                    play_a_song();
                }
                poll_queue_resume(&player.state);
                if what.contains("a song") {
                    assert!(player.state.borrow().remote.parks_unnamed(), "{case}");
                    player.return_to_film();
                }
                assert!(crate::queue_resume::title_waits(&player.state.borrow()));
                is_unnamed("after the second session");
                let rows = player.state.borrow().playlist.list().len();
                assert_eq!(rows, 2, "{case}: nothing of the session is left in it");

                if signs_out {
                    player.sign_in(&server);
                } else {
                    server_back(&server);
                    player.library.resume_queue(None);
                }
                player.settle();
                shows(OTHER);
                is_unnamed("once it is back");
                assert!(!okp_core::jellyfin::keeps_place(&player.stream()), "{case}");
            }
        }
    });
}

/// #1633: the task bar and the window switcher show the title of a window.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_window_of_a_photo_does_not_carry_its_name() {
    on_gtk_thread(|| {
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let name = "A private photo";
        let entry = json!({"id":FILM,"title":name,"kind":"Photo"});
        player.library.open_photo(&entry);
        settle_main_loop(1);
        let windows: Vec<gtk::Window> = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|window| window.downcast().ok())
            .filter(|window: &gtk::Window| {
                let mut named = false;
                let mut left = vec![window.clone().upcast::<gtk::Widget>()];
                while let Some(widget) = left.pop() {
                    let label = widget.downcast_ref::<gtk::Label>();
                    named |= label.is_some_and(|label| label.text() == name);
                    let mut child = widget.first_child();
                    while let Some(next) = child {
                        child = next.next_sibling();
                        left.push(next);
                    }
                }
                named
            })
            .collect();
        assert_eq!(windows.len(), 1, "its name is in the header");
        assert_eq!(windows[0].title().as_deref(), Some("Photo"));
        windows[0].destroy();
    });
}

/// #1629: what the viewer opened after the click on a film stays.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_the_server_answers_late_replaces_nothing_that_was_opened_since() {
    on_gtk_thread(|| {
        let play_songs = |player: &Player| {
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            let ids = vec![SONG.to_owned()];
            player.library.queue_songs(root, album, ids, 0, false);
        };
        let opened = |player: &Player| {
            let film = player.library.playing.borrow();
            let film = film.as_ref().expect("a film");
            (film.id.clone(), film.stream.clone())
        };
        for editions in [1, 2] {
            let mut item = film(FILM, "A Night at Sea");
            item["MediaSourceCount"] = editions.into();
            let server = Server::start(vec![item, film(OTHER, "Harbour")]);
            server.host.music.store(true, Ordering::SeqCst);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album(); // the client plays only what it has listed

            server.host.slow.store(true, Ordering::SeqCst);
            let link = player.a_link();
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            assert!(player.has_chosen_since(link), "it gives way");
            let file = player.open_local("other.mkv");
            server.host.slow.store(false, Ordering::SeqCst);
            player.settle();
            let current = current_history_source(&player.state.borrow());
            assert_eq!(current, Some(PlaylistItem::Local(file)));

            // A song asked for before the film is no later choice, and does not play first.
            let under_it = || {
                let state = player.state.borrow();
                let parked = state.lanes.parked();
                parked.and_then(|parked| parked.queue.list().current().cloned())
            };
            let before = under_it();
            play_songs(&player);
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            player.settle();
            assert_eq!(opened(&player), (FILM.to_owned(), player.stream()));
            assert_eq!(under_it(), before);

            // One asked for after the film is, also when the film has several editions, which are
            // asked for behind it.
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            play_songs(&player);
            player.settle();
            assert!(player.stream().ends_with("/Music.audio"));

            // Of two films the last one opens, also when both were asked for at once.
            player.library.play_home_movie(OTHER.to_owned(), 0.0);
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            player.settle();
            assert_eq!(opened(&player), (FILM.to_owned(), player.stream()));
        }
    });
}

/// #1641: the viewer goes back to what is parked before the server has answered what they asked
/// for. The last choice wins.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_is_parked_comes_back_over_what_was_asked_for_before_it() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let ask_for_songs = || {
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            let ids = vec![SONG.to_owned()];
            player.library.queue_songs(root, album, ids, 0, false);
        };
        let ask_for_a_film = || player.library.play_home_movie(OTHER.to_owned(), 0.0);
        let under_an_album = (MediaLane::Video, Some(MediaLane::Music));

        // A film of the library. It asks the server for a new address.
        let asks: [&dyn Fn(); 2] = [&ask_for_songs, &ask_for_a_film];
        for ask in asks {
            let film = player.open(FILM);
            player.is_on_screen(&film);
            let song = player.play_album();
            ask();
            player.return_to_film();
            assert_eq!(player.stream(), song, "it plays until the film is there");
            player.settle();
            let back = player.stream();
            assert_eq!(player.library.playing_item(&back).as_deref(), Some(FILM));
            assert_eq!(player.lanes(), under_an_album);
        }

        // A file comes back at once.
        let file = player.open_local("film.mkv");
        player.play_album();
        ask_for_songs();
        player.return_to_film();
        assert!(player.plays(&file));
        player.settle();
        assert!(player.plays(&file), "the late album replaces nothing");
        assert_eq!(player.lanes(), under_an_album);

        // The album is the later choice.
        player.play_album();
        player.return_to_film();
        assert!(player.plays(&file));
        ask_for_songs();
        player.settle();
        assert!(player.stream().ends_with("/Music.audio"));
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.play_album();
        player.return_to_film();
        ask_for_songs();
        player.settle();
        assert!(player.stream().ends_with("/Music.audio"));
    });
}

/// #1629: the shelves do not wait for the album of a private session, and do not cost it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_can_be_continued_is_listed_while_an_album_of_the_private_session_is_set_aside() {
    on_gtk_thread(|| {
        for closes in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            Player::start(&server, folder.path()).leave_at(OTHER, 50.0);
            let player = Player::signed_in_private(&server, folder.path());
            let song = player.play_album();
            let film = player.open(FILM);
            player.is_on_screen(&film);
            player.poll_at(20.0);
            if closes {
                crate::playlist_ops::clear_loaded_media_state(&player.state);
            }
            player.poll();
            player.continues(&[]);
            assert!(!player.library.viewing_writable.get());

            player.set_private(false);
            player.poll();
            // Nothing of the film that the session has shown.
            player.continues(&[(OTHER, 50)]);
            assert!(!okp_core::jellyfin::is_withdrawn_song(&song));
            let parked = player.state.borrow().lanes.parked_lane();
            assert_eq!(parked, Some(MediaLane::Music));
            if !closes {
                player.poll_at(30.0);
                player.poll_at(40.0);
                player.continues(&[(OTHER, 50)]);
            }
            player.return_to_film(); // the pill
            player.settle();
            player.is_on_screen(&song);

            // Another session: they are hidden in it, and there again after it.
            player.set_private(true);
            player.poll();
            player.continues(&[]);
            player.set_private(false);
            player.poll();
            player.continues(&[(OTHER, 50)]);
        }
    });
}

/// #1629: the film leaves the queue under a song with its account, or with adult content, and the
/// file behind it comes in front in the private session.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_behind_a_film_that_left_in_a_private_session_is_of_that_session() {
    on_gtk_thread(|| {
        for signs_out in [true, false] {
            for shown in [true, false] {
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                player.library.set_show_adult(true);
                player.settle();
                let film = player.open(FILM);
                player.is_on_screen(&film);
                let behind = folder.path().join("behind.wav");
                fs::write(&behind, wav(LENGTH as u32)).unwrap();
                let item = PlaylistItem::Local(behind.clone());
                crate::playlist_ops::queue_playlist_items(
                    &player.state,
                    vec![item.clone()],
                    QueueInsertMode::Append,
                );
                player.play_song("song.wav");
                player.set_private(true);
                if signs_out {
                    player.library.sign_out();
                } else {
                    player.library.set_show_adult(false);
                }
                player.settle();
                if shown {
                    player.return_to_film();
                }
                player.set_private(false);
                if !shown {
                    player.return_to_film();
                }
                assert!(player.plays(&behind));
                let state = player.state.borrow();
                assert_eq!(state.remote.is_unnamed(state.source_generation), shown);
                assert_eq!(names_nothing(&state), shown);
                assert_eq!(state.history.is_source_suppressed(&item), shown);
            }
        }
    });
}

/// #1636: the server refuses the album that is set aside, and the songs of another one behind it
/// are there first in the private session.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_song_behind_a_withdrawn_one_is_of_the_private_session_that_shows_it() {
    on_gtk_thread(|| {
        for shown in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            let behind = folder.path().join("behind.wav");
            fs::write(&behind, wav(LENGTH as u32)).unwrap();
            let item = PlaylistItem::Local(behind.clone());
            assert!(matches!(
                crate::music_lane::append_album(&player.state, vec![item]),
                QueueOutcome::Queued(1)
            ));
            player.open_local("film.mkv");
            player.set_private(true);
            player.library.set_show_adult(true); // a new policy ends the songs of the one before
            player.settle();
            if shown {
                player.return_to_film();
            }
            player.set_private(false);
            if !shown {
                player.return_to_film();
            }
            assert!(player.plays(&behind));
            let state = player.state.borrow();
            assert_eq!(state.remote.is_unnamed(state.source_generation), shown);
            assert_eq!(names_nothing(&state), shown);
        }
    });
}

/// The answer to an album comes after the viewer has opened something else, from wherever. The
/// last choice wins, and what is set aside stays as it is.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_late_album_replaces_nothing_that_was_opened_since_and_wins_over_what_was_opened_before() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.play_album(); // the client plays only what it has listed
        let ask_for_the_album = || {
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            let ids = vec![SONG.to_owned()];
            player.library.queue_songs(root, album, ids, 0, false);
        };
        let films = folder.path().join("films");
        fs::create_dir(&films).unwrap();
        let film = films.join("film.mkv");
        fs::write(&film, b"media").unwrap();
        let list = folder.path().join("list.m3u");
        fs::write(&list, "films/film.mkv\n").unwrap();
        let item = PlaylistItem::Local(film.clone());

        let a_file = || crate::playlist_ops::load_media_path(&player.state, film.clone());
        let up_next = || {
            assert!(play_list(&player.state, vec![item.clone()]));
        };
        let a_list = || {
            let _ = crate::load_selected_local_paths(&player.state, vec![list.clone()]);
        };
        // It has to be read first, so it opens at a later look of the window.
        let a_folder = || {
            assert!(crate::load_selected_local_paths(
                &player.state,
                vec![films.clone()]
            ));
        };
        let another_program = || {
            let launch = player.state.borrow_mut().last_choice.arrives();
            crate::playlist_ops::counts_as_choice(&player.state, launch);
            crate::playlist_ops::opens_late(&player.state, || {
                crate::playlist_ops::load_media_path(&player.state, film.clone());
            });
        };
        let ways: [(&str, &dyn Fn()); 5] = [
            ("a file", &a_file),
            ("a queue", &up_next),
            ("a list", &a_list),
            ("a folder", &a_folder),
            ("another program", &another_program),
        ];
        let parked = || {
            let state = player.state.borrow();
            let parked = state.lanes.parked();
            parked.and_then(|parked| parked.queue.list().current().cloned())
        };
        for (way, open) in ways {
            player.open_local("before.mkv");
            player.play_song("song.wav");
            let song = PlaylistItem::Local(folder.path().join("song.wav"));

            ask_for_the_album();
            open();
            player.settle();
            settle_playlist(&player.state);
            assert!(player.plays(&film), "{way}");
            assert_eq!(parked(), Some(song), "{way}: the song under it");

            // The other way round.
            let before = player.open_local("before.mkv");
            player.play_song("song.wav");
            open();
            let shown = parked();
            ask_for_the_album();
            player.settle();
            settle_playlist(&player.state);
            assert!(player.stream().ends_with("/Music.audio"), "{way}");
            // A folder that was still being read had replaced nothing yet.
            let under = if shown == Some(PlaylistItem::Local(before.clone())) {
                before
            } else {
                film.clone()
            };
            assert_eq!(parked(), Some(PlaylistItem::Local(under.clone())), "{way}");
            player.return_to_film();
            settle_playlist(&player.state);
            assert!(player.plays(&under), "{way}");
        }
    });
}

/// A link that is checked slowly is the later choice when it was followed after the click on an
/// album or a film, whichever of them is there first.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_link_gives_way_only_to_what_was_asked_for_after_it() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.play_album();
        let songs = || {
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            let ids = vec![SONG.to_owned()];
            player.library.queue_songs(root, album, ids, 0, false);
        };
        let film = || player.library.play_home_movie(FILM.to_owned(), 0.0);
        let films = folder.path().join("films");
        fs::create_dir(&films).unwrap();
        fs::write(films.join("film.mkv"), b"media").unwrap();
        let files = || {
            assert!(crate::load_selected_local_paths(
                &player.state,
                vec![films.clone()]
            ));
        };
        let back = || player.return_to_film();
        let asks: [&dyn Fn(); 4] = [&film, &songs, &back, &files];
        for (which, ask) in asks.into_iter().enumerate() {
            let (before, open) = (
                player.a_link(),
                current_history_source(&player.state.borrow()),
            );
            ask();
            let after = player.a_link();
            assert!(
                player.has_chosen_since(before),
                "{which}: a link from before it"
            );
            player.settle();
            settle_playlist(&player.state);
            assert_ne!(current_history_source(&player.state.borrow()), open);
            assert!(
                !player.has_chosen_since(after),
                "{which}: a link from after it"
            );
        }
    });
}

/// Play on the card of an album whose songs are not known yet. It is chosen at the click, so what
/// the viewer does while they are read is the later choice.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_whose_songs_are_read_first_is_chosen_at_the_click() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.play_album(); // the client has listed it
        let play_the_card = || {
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            player
                .library
                .read_and_play_album(root, album, 0, false, false, |_| {});
        };
        let films = folder.path().join("films");
        fs::create_dir(&films).unwrap();
        let film_there = films.join("film.mkv");
        fs::write(&film_there, b"media").unwrap();
        let shows = |id: &str| {
            let item = player.library.playing_item(&player.stream());
            assert_eq!(item.as_deref(), Some(id));
        };

        // Back to the film under the song, before and after the click.
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.play_song("song.wav");
        play_the_card();
        player.return_to_film();
        player.settle();
        shows(FILM);
        player.play_song("song.wav");
        player.return_to_film();
        play_the_card();
        player.settle();
        assert!(player.stream().ends_with("/Music.audio"));

        // Another film of the library, and a file that opens at once.
        play_the_card();
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        player.settle();
        shows(OTHER);
        play_the_card();
        let file = player.open_local("other.mkv");
        player.settle();
        assert!(player.plays(&file));

        // A folder is read later than the songs, and was chosen before them.
        assert!(crate::load_selected_local_paths(
            &player.state,
            vec![films.clone()]
        ));
        play_the_card();
        player.settle();
        settle_playlist(&player.state);
        assert!(player.stream().ends_with("/Music.audio"));
        // The folder is read before the album is there, or once the file that was in front when it
        // was chosen is back.
        for read_first in [true, false] {
            let file = player.open_local("other.mkv");
            assert!(crate::load_selected_local_paths(
                &player.state,
                vec![films.clone()]
            ));
            play_the_card();
            if read_first {
                settle_playlist(&player.state);
            }
            player.settle();
            assert!(player.stream().ends_with("/Music.audio"), "{read_first}");
            player.return_to_film();
            settle_playlist(&player.state);
            assert!(player.plays(&file), "{read_first}");
            player.play_album();
        }
        let link = player.a_link();
        play_the_card();
        assert!(player.has_chosen_since(link), "one from before the click");
        let link = player.a_link();
        player.settle();
        assert!(!player.has_chosen_since(link), "one from after it");
        play_the_card();
        assert!(crate::load_selected_local_paths(
            &player.state,
            vec![films.clone()]
        ));
        player.settle();
        settle_playlist(&player.state);
        assert!(player.plays(&film_there));
    });
}

/// The viewer goes back to the film, opens a folder instead, and goes back again before anything
/// has opened.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_is_asked_for_again_after_a_folder_comes_back() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.play_song("song.wav");
        let films = folder.path().join("films");
        fs::create_dir(&films).unwrap();
        fs::write(films.join("film.mkv"), b"media").unwrap();
        server.host.slow.store(true, Ordering::SeqCst);
        player.return_to_film();
        assert!(crate::load_selected_local_paths(&player.state, vec![films]));
        player.return_to_film();
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        settle_playlist(&player.state);
        let back = player.library.playing_item(&player.stream());
        assert_eq!(back.as_deref(), Some(FILM));
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
    });
}

/// A title of the last start is clicked, and then an album or a film. The title is answered first.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_title_gives_way_to_what_was_chosen_after_it() {
    on_gtk_thread(|| {
        for (earlier, later) in [
            ("nothing", "nothing"),
            ("nothing", "an album"),
            ("nothing", "a film"),
            ("an album", "nothing"),
            ("a film", "nothing"),
            ("a folder", "nothing"),
        ] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album(); // the client has listed it
            player.open_local("before.mkv");
            let profile = player.library.playlist_profile.borrow().clone().unwrap();
            let rows = [FILM, OTHER].map(|id| {
                let reference = okp_core::queue_resume::JellyfinRef {
                    profile: profile.clone(),
                    item: id.parse().unwrap(),
                    edition: "edit1".to_owned(),
                };
                PlaylistItem::Url(reference.unavailable_row())
            });
            let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
            player.state.borrow_mut().playlist = SessionPlaylist::from(list);
            server.host.away.store(true, Ordering::SeqCst);
            crate::queue_resume::wait_for_account(&player.state, rows[0].clone(), 50.0);
            player.settle();
            server.host.away.store(false, Ordering::SeqCst);
            let ask = |what: &str| match what {
                "an album" => {
                    let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
                    let library = &player.library;
                    library.read_and_play_album(root, album, 0, false, false, |_| {});
                }
                "a film" => player.library.play_home_movie(FILM.to_owned(), 0.0),
                "a folder" => player.open_a_folder(),
                _ => {}
            };
            ask(earlier);
            crate::playlist_ops::jump_playlist_index(&player.state, 1);
            ask(later);
            player.settle();
            settle_playlist(&player.state);
            let open = player.stream();
            if later == "an album" {
                assert!(open.ends_with("/Music.audio"), "{open}");
            } else {
                let expected = if later == "a film" { FILM } else { OTHER };
                assert_eq!(
                    player.library.playing_item(&open).as_deref(),
                    Some(expected)
                );
            }
        }
    });
}

impl Player {
    /// A link that is followed now. It is checked for a while, and opens if nothing was chosen
    /// since.
    fn a_link(&self) -> Choice {
        self.state.borrow_mut().last_choice.arrives()
    }

    fn has_chosen_since(&self, link: Choice) -> bool {
        self.state.borrow().last_choice.has_later_than(link)
    }

    /// It has to be read first, and opens at a later look of the window.
    fn open_a_folder(&self) {
        let films = self.folder.join("a-folder");
        fs::create_dir_all(&films).unwrap();
        fs::write(films.join("film.mkv"), b"media").unwrap();
        assert!(crate::load_selected_local_paths(&self.state, vec![films]));
    }
}

/// #1664: Play on its card, a click in History or on Home, and a link.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_video_of_the_last_start_wins_over_a_folder_that_is_still_being_read() {
    on_gtk_thread(|| {
        for on_its_card in [true, false] {
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            let page = PlaylistItem::Url("https://www.youtube.com/watch?v=vidWaits001".to_owned());
            {
                let mut state = player.state.borrow_mut();
                let list = Playlist::from_items(vec![page.clone()], Some(&page), false);
                state.playlist = SessionPlaylist::from(list);
                state.queue_resume.wait(page.clone(), 1.0);
            }
            crate::queue_resume::wait_for_play(&player.state, page.clone(), 1.0);
            player.open_a_folder();
            if on_its_card {
                crate::playback::toggle_play_pause(&player.state);
            } else {
                crate::playlist_ops::load_media_url(&player.state, address_of(&page));
            }
            settle_playlist(&player.state);
            let open = current_history_source(&player.state.borrow());
            assert_eq!(open, Some(page), "on its card: {on_its_card}");
        }
    });
}

fn address_of(item: &PlaylistItem) -> String {
    match item {
        PlaylistItem::Url(url) => url.clone(),
        PlaylistItem::Local(path) => panic!("no address: {}", path.display()),
    }
}

/// #1664: the album brings a queue of its own, so what was added while it was asked for goes
/// behind it. When it does not open, it goes where it would have gone at once.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_added_while_another_one_is_on_its_way_is_not_lost() {
    on_gtk_thread(|| {
        for opens in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album(); // the client has listed it
            let song = player.play_song("song.wav");
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            let library = &player.library;
            library.read_and_play_album(root, album, 0, false, false, |_| {});
            let added = PlaylistItem::Local(folder.path().join("added.wav"));
            fs::write(folder.path().join("added.wav"), b"media").unwrap();
            library.append_album(vec![added.clone()], "Added");
            if !opens {
                player.open_local("film.mkv"); // the later choice
            }
            player.settle();
            let state = player.state.borrow();
            let queue = if opens {
                state.playlist.list()
            } else {
                state.lanes.parked().unwrap().queue.list()
            };
            let items = queue.items();
            assert_eq!(items.last(), Some(&added), "opens: {opens}");
            assert_eq!(items.len(), 2, "{items:?}");
            if opens {
                assert!(address_of(&items[0]).ends_with("/Music.audio"));
            } else {
                assert_eq!(items[0], PlaylistItem::Local(song));
            }
        }
    });
}

/// #1664: the page that says so is not on screen when the click was on Home or in Music.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_expired_sign_in_is_told_to_whoever_asked_for_a_film_or_an_album() {
    on_gtk_thread(|| {
        for film in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            server.host.expired.store(true, Ordering::SeqCst);
            if film {
                player.library.play_home_movie(FILM.to_owned(), 0.0);
            } else {
                let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
                let library = &player.library;
                library.read_and_play_album(root, album, 0, false, false, |_| {});
            }
            player.settle();
            let message = "Your Jellyfin sign-in has expired. Sign in again.";
            assert_eq!(player.told(message), 1, "film: {film}: {:?}", player.toasts);
        }
    });
}

impl Player {
    /// Play of the album of the library, whose songs are read first.
    fn ask_for_the_album(&self) {
        let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
        self.library
            .read_and_play_album(root, album, 0, false, false, |_| {});
    }

    /// "Up Next" on an album of the disk.
    fn add_local_album(&self, name: &str) -> PlaylistItem {
        let song = self.folder.join(name);
        fs::write(&song, wav(5)).unwrap();
        let song = PlaylistItem::Local(song);
        self.library.append_album(vec![song.clone()], name);
        song
    }

    fn up_next(&self) -> Vec<PlaylistItem> {
        self.state.borrow().playlist.list().items().to_vec()
    }

    /// Close Media, or Stop of the desktop.
    fn close_media(&self) -> bool {
        let toast = self.library.status_toast.borrow().clone().unwrap();
        crate::playback::close_current_media(&self.state, &toast)
    }

    /// A film that is over, and behind it a title of the last start that waits for its server.
    fn before_a_waiting_title(server: &Server, folder: &Path) -> Self {
        let player = Self::plain_start(folder);
        player.sign_in(server);
        let first = folder.join("first.wav");
        fs::write(&first, wav(5)).unwrap();
        let reference = okp_core::queue_resume::JellyfinRef {
            profile: player.library.playlist_profile.borrow().clone().unwrap(),
            item: OTHER.parse().unwrap(),
            edition: "edit1".to_owned(),
        };
        let rows = vec![
            PlaylistItem::Local(first.clone()),
            PlaylistItem::Url(reference.unavailable_row()),
        ];
        let list = Playlist::from_items(rows.clone(), Some(&rows[0]), false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 0));
        assert!(player.plays(&first));
        assert_eq!(player.up_next(), rows);
        player
    }
}

/// #1664: Up Next of a public queue names nothing that a private session added.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_added_in_a_private_session_does_not_follow_an_album_chosen_after_it() {
    on_gtk_thread(|| {
        for something_plays in [true, false] {
            let server = two_films_and_an_album();
            two_songs(&server);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album(); // the client has listed it
            player.close_media();
            player.set_private(true);
            if something_plays {
                player.play_song("private.wav");
            }
            player.ask_for_a_song(OTHER_SONG, true);
            // The answers are taken by the main loop, which has not run since.
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            player.ask_for_a_song(SONG, false);
            player.settle();
            assert!(player.stream().ends_with("/Music.audio"));
            assert_eq!(player.up_next().len(), 1, "plays: {something_plays}");
            assert!(!player.state.borrow().playlist.is_private());
        }
    });
}

/// #1664: it is in Up Next at the click, and the viewer is told so.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_goes_into_up_next_at_once_whatever_the_server_still_owes() {
    on_gtk_thread(|| {
        let added = "Added album to Up Next";
        for given_up in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            let mut front = PlaylistItem::Local(player.play_song("first.wav"));
            player.ask_for_the_album();
            if given_up {
                front = PlaylistItem::Local(player.play_song("second.wav"));
            }
            let album = player.add_local_album("added.wav");
            assert_eq!(player.up_next(), [front.clone(), album.clone()]);
            assert_eq!(player.told(added), 1, "given up: {given_up}");
            if !given_up {
                // Another queue, which holds only what it brings.
                front = PlaylistItem::Local(player.play_song("third.wav"));
            }
            player.settle();
            let expected = if given_up {
                vec![front, album]
            } else {
                vec![front]
            };
            assert_eq!(player.up_next(), expected, "given up: {given_up}");
            assert_eq!(player.told(added), 1, "given up: {given_up}");
        }
    });
}

/// #1664: the reason stays on screen, and nothing that was added covers it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn why_an_album_did_not_open_is_the_last_word() {
    on_gtk_thread(|| {
        for why in ["expired", "away", "adult content"] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.set_show_adult(true);
            player.settle();
            player.play_album();
            player.close_media();
            match why {
                "expired" => server.host.expired.store(true, Ordering::SeqCst),
                "away" => server.host.away.store(true, Ordering::SeqCst),
                _ => {}
            }
            player.ask_for_the_album();
            player.add_local_album("added.wav");
            // Nothing plays, so it can only go behind the album.
            assert_eq!(player.told("Added album to Up Next"), 1, "{why}");
            if why == "adult content" {
                player.library.set_show_adult(false);
            }
            player.settle();
            let last = player.toasts.borrow().last().cloned().unwrap();
            assert!(last.contains("added.wav"), "{why}: {last}");
            assert!(!last.starts_with("Added album"), "{why}: {last}");
            assert!(!last.starts_with("Play a song"), "{why}: {last}");
            assert_eq!(player.up_next(), [], "{why}");
        }
    });
}

/// #1664: the end of what plays, which may also wait for a folder that then gives way.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_title_that_was_chosen_last_outlives_the_end_of_what_plays() {
    on_gtk_thread(|| {
        for a_folder_first in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::before_a_waiting_title(&server, folder.path());
            if a_folder_first {
                player.open_a_folder();
                player.state.borrow_mut().playlist.end_of_file();
                crate::playlist_ops::jump_playlist_index(&player.state, 1);
            } else {
                crate::playlist_ops::jump_playlist_index(&player.state, 1);
                player.state.borrow_mut().playlist.end_of_file();
            }
            crate::playlist_ops::poll_playlist(&player.state);
            let state = player.state.borrow();
            assert!(state.current_file.is_none(), "the file is over");
            assert_eq!(state.playlist.list().len(), 2);
            drop(state);
            player.settle();
            settle_playlist(&player.state);
            let open = player.library.playing_item(&player.stream());
            assert_eq!(open.as_deref(), Some(OTHER), "{a_folder_first}");

            // Over as well, it is not waited for any more.
            player.state.borrow_mut().playlist.end_of_file();
            crate::playlist_ops::poll_playlist(&player.state);
            assert_eq!(player.up_next(), []);
        }
    });
}

/// #1664: Close is the later choice, and says so.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn close_gives_up_what_the_library_still_owes() {
    on_gtk_thread(|| {
        for what in ["a film", "an album", "a film under a song", "a title"] {
            for plays in [true, false] {
                if !plays && what == "a film under a song" {
                    continue; // the song is what plays
                }
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = if what == "a title" {
                    Player::before_a_waiting_title(&server, folder.path())
                } else {
                    let player = Player::plain_start(folder.path());
                    player.sign_in(&server);
                    player.play_album();
                    player.close_media();
                    player
                };
                match what {
                    "a film under a song" => {
                        let film = player.open(FILM);
                        player.is_on_screen(&film);
                        player.play_song("song.wav");
                    }
                    "a title" => {}
                    _ if plays => {
                        player.open_local("before.mkv");
                    }
                    _ => {}
                }
                match what {
                    "a film" => player.library.play_home_movie(FILM.to_owned(), 0.0),
                    "an album" => player.ask_for_the_album(),
                    "a title" => {
                        crate::playlist_ops::jump_playlist_index(&player.state, 1);
                        if !plays {
                            player.state.borrow_mut().playlist.end_of_file();
                            crate::playlist_ops::poll_playlist(&player.state);
                        }
                    }
                    _ => player.return_to_film(),
                }
                assert!(player.close_media(), "{what}, plays: {plays}");
                let told = player.toasts.borrow().last().cloned().unwrap();
                assert!(told.ends_with("No longer waiting for Jellyfin"), "{told}");
                player.settle();
                let state = player.state.borrow();
                assert!(
                    current_history_source(&state).is_none(),
                    "{what}, plays: {plays}"
                );
                drop(state);
                assert!(!player.close_media(), "nothing is waited for now");
            }
        }

        // The end of the queue is no choice.
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        crate::playlist_ops::clear_loaded_media_state(&player.state);
        player.settle();
        let open = player.library.playing_item(&player.stream());
        assert_eq!(open.as_deref(), Some(FILM));
    });
}

/// #1664: the account that leaves takes only its own film away.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_was_chosen_last_opens_when_the_library_film_is_taken_away() {
    on_gtk_thread(|| {
        for how in ["a sign-out", "adult content"] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.set_show_adult(true);
            player.settle();
            let film = player.open(FILM);
            player.is_on_screen(&film);
            player.open_a_folder();
            if how == "a sign-out" {
                player.library.sign_out();
            } else {
                player.library.set_show_adult(false);
            }
            assert!(player.state.borrow().current_url.is_none(), "{how}");
            settle_playlist(&player.state);
            player.settle();
            let chosen = folder.path().join("a-folder/film.mkv");
            assert!(player.plays(&chosen), "{how}");
        }
    });
}

/// The album of the library has two songs.
fn two_songs(server: &Server) {
    let song = |id| json!({"Id":id,"Name":"A Song","Type":"Audio","AlbumId":ALBUM});
    let songs = [SONG, OTHER_SONG].map(song).to_vec();
    let mut folders = server.host.folders.lock().unwrap();
    folders.insert(ALBUM.to_owned(), songs);
}

impl Player {
    /// Play of one song of the album, or Up Next with `append`.
    fn ask_for_a_song(&self, song: &str, append: bool) {
        let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
        self.library
            .queue_songs(root, album, vec![song.to_owned()], 0, append);
    }

    fn click_the_title(&self) {
        crate::playlist_ops::jump_playlist_index(&self.state, 1);
    }

    fn what_plays_ends(&self) {
        self.state.borrow_mut().playlist.end_of_file();
        crate::playlist_ops::poll_playlist(&self.state);
        assert!(current_history_source(&self.state.borrow()).is_none());
    }

    fn last_word(&self) -> String {
        self.toasts.borrow().last().cloned().unwrap_or_default()
    }
}

/// #1664: nobody is asked for it any more, so Close names no wait, and the queue ends as any does.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_title_that_was_refused_is_not_waited_for() {
    on_gtk_thread(|| {
        for why in ["away", "another account", "a sign-out"] {
            for then in ["close", "the end", "the end before the answer"] {
                let case = format!("{why}, {then}");
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = Player::before_a_waiting_title(&server, folder.path());
                match why {
                    "away" => server.host.away.store(true, Ordering::SeqCst),
                    "another account" => drop(player.library.playlist_profile.take()),
                    _ => {}
                }
                player.click_the_title();
                let early = then == "the end before the answer";
                if early && why == "another account" {
                    continue; // that is known at the click
                }
                if early {
                    player.what_plays_ends();
                    assert_eq!(player.up_next().len(), 2, "{case}");
                }
                if why == "a sign-out" {
                    player.library.sign_out();
                }
                player.settle();
                match then {
                    "close" => {
                        assert!(player.close_media(), "{case}");
                        assert_eq!(player.last_word(), "Media closed", "{case}");
                    }
                    "the end" => player.what_plays_ends(),
                    _ => {}
                }
                assert_eq!(player.up_next(), [], "{case}");
                assert!(!player.close_media(), "{case}");
            }
        }
    });
}

/// #1664: the click only says why nobody can be asked.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_title_that_nobody_can_be_asked_for_gives_up_nothing() {
    on_gtk_thread(|| {
        for signed_out in [true, false] {
            for retry in [true, false] {
                let case = format!("signed out: {signed_out}, Retry: {retry}");
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = Player::before_a_waiting_title(&server, folder.path());
                if signed_out {
                    player.library.sign_out();
                } else {
                    crate::playback::set_private_session(&mut player.state.borrow_mut(), true);
                }
                player.settle();
                let title = player.up_next()[1].clone();
                player.open_a_folder();
                if retry {
                    let title = network_media::LoadFailureSource::url(address_of(&title));
                    player.state.borrow_mut().retry_load_source = Some(title);
                    crate::playlist_ops::retry_failed_media(&player.state);
                } else {
                    player.click_the_title();
                }
                let says = if signed_out {
                    "Sign in to Jellyfin"
                } else {
                    "End the private session"
                };
                assert_eq!(player.told(says), 1, "{case}: {:?}", player.toasts);
                settle_playlist(&player.state);
                let chosen = folder.path().join("a-folder/film.mkv");
                assert!(player.plays(&chosen), "{case}");
            }
        }
    });
}

/// #1664: the viewer has turned to something else, and hears no more of the title.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_title_that_was_given_up_is_not_spoken_of() {
    on_gtk_thread(|| {
        for closes in [true, false] {
            for signs_in in [true, false] {
                let case = format!("closes: {closes}, signs in: {signs_in}");
                let server = two_films_and_an_album();
                let folder = tempfile::tempdir().unwrap();
                let player = Player::before_a_waiting_title(&server, folder.path());
                server.host.away.store(true, Ordering::SeqCst);
                player.click_the_title();
                if signs_in {
                    // It was clicked while the saved sign-in was on its way.
                    let title = player.state.borrow().title_asked.clone();
                    *player.library.chosen_title.borrow_mut() = title;
                }
                if closes {
                    player.close_media();
                } else {
                    player.open_local("later.mkv");
                }
                let said = player.toasts.borrow().len();
                if signs_in {
                    player.library.resume_queue(None);
                }
                player.settle();
                let toasts = player.toasts.borrow();
                assert_eq!(toasts[said..], [] as [String; 0], "{case}");
            }
        }
    });
}

/// #1664: the sign-in that is saved could not be used, because the server is away.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn whoever_waits_for_a_title_hears_that_the_sign_in_failed() {
    on_gtk_thread(|| {
        for later_choice in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::before_a_waiting_title(&server, folder.path());
            player.click_the_title();
            let title = player.state.borrow().title_asked.clone();
            assert!(title.is_some());
            *player.library.chosen_title.borrow_mut() = title;
            if later_choice {
                player.open_local("later.mkv");
            }
            let reply = json!({"error":"The server is away."});
            player.library.queue_still_waits(&reply);
            let told = player.told("The server is away. Your place is kept.");
            assert_eq!(told, usize::from(!later_choice), "{:?}", player.toasts);
            // It still opens after a later sign-in.
            assert!(player.library.chosen_title.borrow().is_some());
        }
    });
}

/// #1664: the server answers in turn, so what was added first is known once an album is chosen.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn only_what_was_added_after_an_album_was_chosen_goes_behind_it() {
    on_gtk_thread(|| {
        for added_first in [true, false] {
            let server = two_films_and_an_album();
            two_songs(&server);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album(); // the client has listed it
            player.play_song("front.wav");
            if added_first {
                player.ask_for_a_song(OTHER_SONG, true);
                player.ask_for_a_song(SONG, false);
            } else {
                player.ask_for_a_song(SONG, false);
                player.ask_for_a_song(OTHER_SONG, true);
            }
            player.settle();
            assert!(player.stream().ends_with("/Music.audio"));
            let expected = if added_first { 1 } else { 2 };
            assert_eq!(player.up_next().len(), expected, "first: {added_first}");
        }
    });
}

/// #1762: with a real engine and the polls of the window. The server goes away in the middle of a
/// song: a card, and Play begins where it stopped, as Retry does.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_song_that_is_cut_short_goes_on_with_play() {
    use network_media::MediaLoadState::{Failed, Playing};
    on_gtk_thread(|| {
        // More than the engine and the system hold on the way.
        let films = vec![film(FILM, "A Night at Sea")];
        let server = Server::start_with(films, matroska(1800, "eng"));
        server.host.music.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let small = [
            ("demuxer-max-bytes".to_owned(), "65536".to_owned()),
            ("demuxer-max-back-bytes".to_owned(), "0".to_owned()),
        ];
        let state = player.state.borrow();
        state.mpv.as_ref().unwrap().apply_options(&small).unwrap();
        drop(state);
        let song = player.play_album();
        let toast = crate::StatusToast::new();
        let look = || {
            crate::track_popovers::drain_mpv_events(&player.state, &toast);
            crate::playlist_ops::refresh_history(&player.state);
            crate::playlist_ops::poll_playlist(&player.state);
            crate::playlist_ops::sync_round(&player.state, Instant::now());
        };
        let load = || player.state.borrow().media_load_state;
        let place = || player.playback().time_pos;
        player.until("the song plays", || {
            look();
            load() == Playing && place().is_some_and(|at| at > 0.2)
        });
        assert!(crate::playback::seek_absolute(&player.state, 20.0));
        player.until("further on", || {
            look();
            place().is_some_and(|at| at > 20.3)
        });
        server.host.away.store(true, Ordering::SeqCst);
        assert!(crate::playback::seek_absolute(&player.state, 1500.0));
        player.until("the card", || {
            look();
            load() == Failed
        });
        assert_eq!(player.card(), okp_core::jellyfin::SONG_BROKE_OFF);
        assert_eq!(player.stream(), song);
        let played = {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().last_place().unwrap()
        };
        assert!(played > 20.0 && played < 60.0, "{played}");
        // Pause of the desktop has nothing to pause, and does not try again.
        crate::mpris::set_playback_paused(&player.state, true);
        assert_eq!(load(), Failed);
        // The server is still away. Play says so again.
        assert!(crate::playback::play_or_pause(&player.state));
        assert_ne!(load(), Failed);
        player.until("another card", || {
            look();
            load() == Failed
        });
        server.host.away.store(false, Ordering::SeqCst);
        crate::mpris::set_playback_paused(&player.state, false);
        player.until("it goes on", || {
            look();
            load() == Playing && place().is_some_and(|at| at > 0.0)
        });
        let at = place().unwrap();
        assert!((at - played).abs() < 1.5, "{at}, not {played}");
        assert_eq!(player.stream(), song);
        server.never_heard_of_playback();
    });
}

/// #1753: such a film stays under the song when its account has gone, but not its subtitle files.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_subtitle_files_of_a_film_that_waits_for_its_account_are_gone() {
    on_gtk_thread(|| {
        let mut sea = reported(film(FILM, "A Night at Sea"), 60.0);
        sea["MediaStreams"] = json!([{"Type":"Subtitle","IsExternal":true,
            "IsTextSubtitleStream":true,"Codec":"subrip","Index":0,"Language":"heb"}]);
        let server = Server::start(vec![sea]);
        let folder = tempfile::tempdir().unwrap();
        Player::watched(&server, folder.path());
        let player = Player::plain_start(folder.path());
        player.shows_the_film();
        player.sign_in(&server);
        film_has_loaded(&player);
        after_polls(&player, "the file is there", || {
            subtitles_of(&player).0 == ["heb"]
        });
        let tracks = crate::track_popovers::read_tracks(&player.state);
        let mut files = tracks.into_iter().filter_map(|it| it.external_filename);
        let file = PathBuf::from(files.next().unwrap());
        player.play_song("song.wav");
        film_has_loaded(&player);
        assert!(file.exists(), "it waits with the film");
        player.library.sign_out();
        assert_eq!(player.lanes(), (MediaLane::Music, Some(MediaLane::Video)));
        assert!(!file.exists());
    });
}

/// A web server with 900 seconds of sound. It sends nothing from the byte `wall` on, however often it
/// is asked.
fn web_film(wall: &Arc<AtomicUsize>) -> String {
    let media = Arc::new(wav(900));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/film.wav", listener.local_addr().unwrap());
    let host = (media, Arc::clone(wall));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, (media, wall)) = (stream.unwrap(), host.clone());
            std::thread::spawn(move || {
                let mut from = 0;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap_or_default().to_ascii_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        from = range.split('-').next().unwrap().parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let end = wall.load(Ordering::SeqCst).min(media.len());
                if from >= end {
                    return;
                }
                let head = format!(
                    "HTTP/1.1 206 Partial\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    media.len() - 1,
                    media.len(),
                    media.len() - from
                );
                // The engine can hang up at any time.
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&media[from..end]);
            });
        }
    });
    url
}

/// The bytes of [`web_film`] before second `at`.
fn web_bytes(at: usize) -> usize {
    wav(900).len() / 900 * at
}

impl Player {
    /// The polls of the window. `queue`: also the one of the queue, which comes less often.
    fn look(&self, toast: &crate::StatusToast, queue: bool) {
        crate::track_popovers::drain_mpv_events(&self.state, toast);
        crate::playlist_ops::refresh_history(&self.state);
        crate::playlist_ops::poll_playlist(&self.state);
        crate::playlist_ops::sync_round(&self.state, Instant::now());
        if queue {
            poll_queue_resume(&self.state);
        }
    }

    fn load_state(&self) -> network_media::MediaLoadState {
        self.state.borrow().media_load_state
    }

    /// Play `url`, with a song behind it.
    fn plays_web_film(folder: &Path, url: &str, toast: &crate::StatusToast) -> Self {
        let player = Self::plain_start(folder);
        let song = folder.join("song.wav");
        fs::write(&song, wav(60)).unwrap();
        let rows = vec![PlaylistItem::Url(url.to_owned()), PlaylistItem::Local(song)];
        assert!(crate::playlist_ops::play_list(&player.state, rows));
        player.plays_on(toast, 0.2);
        player
    }

    /// The film was left at 30 seconds, and the next start of the player plays it there.
    fn plays_web_film_again(folder: &Path, url: &str, toast: &crate::StatusToast) -> Self {
        let player = Self::plays_web_film(folder, url, toast);
        assert!(crate::playback::seek_absolute(&player.state, 30.0));
        player.plays_on(toast, 30.2);
        player.close();
        let player = Self::plain_start(folder);
        player.until("the queue is back", || {
            player.look(toast, true);
            player.load_state() == network_media::MediaLoadState::Playing && player.paused_at(30.2)
        });
        assert_eq!(player.stream(), url);
        assert!(crate::playback::play_or_pause(&player.state));
        player.plays_on(toast, 30.5);
        player
    }

    fn plays_on(&self, toast: &crate::StatusToast, from: f64) {
        self.until("it plays", || {
            self.look(toast, true);
            self.load_state() == network_media::MediaLoadState::Playing
                && self.playback().time_pos.is_some_and(|at| at > from)
        });
    }
}

/// #1762: a plain web address, with a real engine and the polls of the window. Its server goes away in
/// the middle: a card, Up Next stays, and Retry goes on there. A whole one ends as any other. So does
/// the queue of the last start, which keeps a place of its own.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_web_address_that_is_cut_short_says_so_and_goes_on_there() {
    use crate::playlist_ops as queue;
    use network_media::MediaLoadState::{Failed, Playing};
    on_gtk_thread(|| {
        // The last one: the queue does not look between the place and the break.
        for (restored, polls) in [(false, true), (true, true), (true, false)] {
            let case = format!("restored {restored}, polls {polls}");
            let wall = Arc::new(AtomicUsize::new(web_bytes(60)));
            let url = web_film(&wall);
            let folder = tempfile::tempdir().unwrap();
            let toast = crate::StatusToast::new();
            let player = if restored {
                Player::plays_web_film_again(folder.path(), &url, &toast)
            } else {
                Player::plays_web_film(folder.path(), &url, &toast)
            };
            let look = || player.look(&toast, polls);
            let load = || player.load_state();
            let place = || player.playback().time_pos;
            let index = || player.state.borrow().playlist.list().current_index();
            assert!(crate::playback::seek_absolute(&player.state, 57.0));
            player.until("further on", || {
                look();
                place().is_some_and(|at| at > 57.3)
            });
            // Behind the break, where nothing ever comes. The window saves while it waits.
            assert!(crate::playback::seek_absolute(&player.state, 800.0));
            player.until("the seek waits", || {
                look();
                place().is_some_and(|at| at > 700.0)
            });
            look();
            queue::save_current_progress(&player.state);
            let row = PlaylistItem::Url(url.clone());
            let queued = || player.state.borrow().queue_resume.place_of(&row);
            assert_eq!(queued().is_some(), restored);
            if polls {
                player.until("the queue goes back to what was played", || {
                    look();
                    queued().is_none_or(|at| at < 61.0)
                });
                assert_ne!(load(), Failed, "before the break: {case}");
            }
            let since = Instant::now();
            while load() != Failed {
                look();
                assert!(since.elapsed() < Duration::from_secs(40), "no card: {case}");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(player.card(), okp_session::repeat_round::WEB_BROKE_OFF);
            assert_eq!(index(), Some(0));
            let kept = crate::queue_resume::place_in_history(&player.state.borrow(), &row);
            assert!((56.5..61.0).contains(&kept), "{kept}: {case}");
            assert_eq!(queued().is_some(), restored);
            if let Some(queued) = queued() {
                assert!(
                    (56.5..61.0).contains(&queued),
                    "{queued} in the queue: {case}"
                );
            }
            wall.store(usize::MAX, Ordering::SeqCst);
            queue::retry_failed_media(&player.state);
            player.until("it goes on", || {
                look();
                load() == Playing && place().is_some_and(|at| at > kept - 1.0)
            });
            let at = place().unwrap();
            assert!(at < kept + 3.0, "{at}, not {kept}: {case}");
            // To its honest end, with a connection that was lost before.
            assert!(crate::playback::seek_absolute(&player.state, 899.0));
            player.until("the next row", || {
                look();
                assert_ne!(load(), Failed);
                index() == Some(1) && load() == Playing
            });
        }
    });
}

/// #1762: a seek that arrives moves the place of a queue that came back, also while it is paused, and
/// the next start goes on there.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_seek_that_arrives_in_a_restored_queue_is_kept() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            let url = web_film(&Arc::new(AtomicUsize::new(usize::MAX)));
            let folder = tempfile::tempdir().unwrap();
            let toast = crate::StatusToast::new();
            let player = Player::plays_web_film_again(folder.path(), &url, &toast);
            if paused {
                assert!(crate::playback::play_or_pause(&player.state));
                player.until("it is paused", || {
                    player.look(&toast, true);
                    player.playback().paused
                });
            }
            assert!(crate::playback::seek_absolute(&player.state, 500.0));
            let row = PlaylistItem::Url(url.clone());
            player.until("the queue has the place", || {
                player.look(&toast, true);
                let place = player.state.borrow().queue_resume.place_of(&row);
                place.is_some_and(|at| (499.0..505.0).contains(&at))
            });
            let left = player.playback().time_pos.unwrap();
            player.close();
            let player = Player::plain_start(folder.path());
            player.until("it is back there", || {
                player.look(&toast, true);
                player.paused_at(left)
            });
            assert_eq!(player.stream(), url);
            player.close();
        }
    });
}

/// #1825: the player closes, or a song starts over the film, while a seek waits for a server that has
/// gone. The film is found where it was played, and not at the target.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn what_is_kept_while_a_seek_waits_is_where_the_film_was_played() {
    on_gtk_thread(|| {
        for (restored, closes) in [(false, true), (true, true), (false, false), (true, false)] {
            let case = format!("restored {restored}, closes {closes}");
            let wall = Arc::new(AtomicUsize::new(web_bytes(60)));
            let url = web_film(&wall);
            let folder = tempfile::tempdir().unwrap();
            let toast = crate::StatusToast::new();
            let player = if restored {
                Player::plays_web_film_again(folder.path(), &url, &toast)
            } else {
                Player::plays_web_film(folder.path(), &url, &toast)
            };
            assert!(crate::playback::seek_absolute(&player.state, 57.0));
            player.plays_on(&toast, 57.3);
            assert!(crate::playback::seek_absolute(&player.state, 800.0));
            player.until("the seek waits", || {
                player.look(&toast, true);
                player.playback().time_pos.is_some_and(|at| at > 700.0)
            });
            player.waits_in_vain(|| player.look(&toast, true));
            let player = if closes {
                player.close();
                wall.store(usize::MAX, Ordering::SeqCst);
                Player::plain_start(folder.path())
            } else {
                crate::music_lane::sync_loaded(&player.state, true); // as the window does
                player.play_song("over.wav");
                let parked = crate::music_lane::parked_summary(&player.state.borrow());
                let (_, _, at) = parked.expect("the film waits under the song");
                assert!((56.5..61.0).contains(&at), "{at}: {case}");
                wall.store(usize::MAX, Ordering::SeqCst);
                player.return_to_film();
                player
            };
            player.until("the film is back", || {
                player.look(&toast, true);
                player.load_state() == network_media::MediaLoadState::Playing
                    && player.state.borrow().current_url.as_deref() == Some(url.as_str())
                    && player.playback().time_pos.is_some_and(|at| at > 1.0)
            });
            let at = player.playback().time_pos.unwrap();
            assert!((56.5..64.0).contains(&at), "{at}: {case}");
        }
    });
}

#[test]
#[ignore = "needs a display server"]
fn update_press_resumes_a_restored_jellyfin_film_unless_the_viewer_acts_during_lookup() {
    on_gtk_thread(|| {
        for action in ["nothing", "pause", "seek", "close", "sign out"] {
            let server = server();
            let folder = tempfile::tempdir().unwrap();
            let saved = Player::watched(&server, folder.path());
            okp_core::play_on::leave_mark(folder.path()).unwrap();
            let player = Player::plain_start(folder.path());
            let pressed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                .to_string();
            crate::queue_resume::begin_play_on(
                &mut player.state.borrow_mut(),
                false,
                Some(&pressed),
            );
            player.shows_the_film();
            match action {
                "pause" => crate::mpris::set_playback_paused(&player.state, true),
                "seek" => {
                    crate::playback::seek_absolute(&player.state, 10.0);
                }
                "close" => {
                    assert!(crate::playback::close_current_media(
                        &player.state,
                        &crate::StatusToast::new(),
                    ));
                }
                _ => {}
            }
            player.sign_in(&server);
            if action == "sign out" {
                // The film waits for its account again, and does not go on when the viewer is back.
                player.library.sign_out();
                player.settle();
                assert!(player.state.borrow().play_on.is_none());
                assert!(okp_core::jellyfin::is_resume_placeholder(&player.stream()));
                player.sign_in(&server);
            }
            if action == "close" {
                player.settle();
                assert!(player.state.borrow().playlist.list().is_empty());
                assert!(player.state.borrow().current_url.is_none());
                continue;
            }
            player.until("the film is back at its place", || {
                poll_queue_resume(&player.state);
                let playback = player.playback();
                if playback.time_pos.is_some_and(|at| (at - saved).abs() < 2.0) {
                    player.state.borrow_mut().media_load_state =
                        network_media::MediaLoadState::Playing;
                    poll_queue_resume(&player.state);
                    return player.playback().paused == (action != "nothing");
                }
                false
            });
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_jellyfin_switch_keeps_playing_or_returns_paused_with_new_grants() {
    on_gtk_thread(|| {
        for music in [false, true] {
            for action in [
                "toggle",
                "replace",
                "close",
                "sign out",
                "switch account",
                "replace account",
                "clear",
                "crash",
            ] {
                let server = two_films_and_an_album();
                server
                    .host
                    .items
                    .lock()
                    .unwrap()
                    .push(json!({"Id":SONG,"Name":"A Song","Type":"Audio","AlbumId":ALBUM}));
                let folder = tempfile::tempdir().unwrap();
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                let original = if music {
                    player.play_album()
                } else {
                    player.open(FILM)
                };
                player.until("playing", || player.playback().time_pos.is_some());
                player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
                let generation = player.state.borrow().source_generation;
                assert!(crate::playback::switch_private_session(&player.state));
                assert!(
                    player.state.borrow().queue_resume.has_public_local(),
                    "{music} {action}"
                );
                assert_eq!(generation, player.state.borrow().source_generation);
                player.until("checkpoint", || player.document().exists());
                if action == "crash" {
                    player.play_song("guest.wav");
                    let disk = fs::read_to_string(player.document()).unwrap();
                    for secret in [
                        "guest.wav",
                        "://",
                        "private-token",
                        "A Song",
                        "Night at Sea",
                    ] {
                        assert!(!disk.contains(secret));
                    }
                    drop(player); // No quit or exit from the private session.
                    let restarted = Player::plain_start(folder.path());
                    let placeholder = restarted.shows_the_film();
                    assert!(okp_core::jellyfin::is_resume_placeholder(&placeholder));
                    restarted.sign_in(&server);
                    restarted.until("paused after restart", || restarted.paused_at(0.0));
                    assert_ne!(restarted.stream(), original);
                    assert_eq!(
                        restarted.state.borrow().lanes.active() == MediaLane::Music,
                        music
                    );
                    continue;
                }
                match action {
                    "toggle" => (),
                    "replace" => {
                        player.play_song("guest.wav");
                    }
                    "sign out" | "switch account" | "replace account" => {
                        if action != "replace account" {
                            player.library.sign_out();
                            player.settle();
                        }
                        if action != "sign out" {
                            server.host.account.store(2, Ordering::SeqCst);
                            player.sign_in(&server);
                            assert!(player.state.borrow().private_session);
                            assert!(!player.state.borrow().queue_resume.has_public_local());
                            assert!(!player.document().exists());
                        }
                    }
                    "clear" => {
                        crate::playback::clear_history_state(&mut player.state.borrow_mut())
                            .unwrap();
                        crate::playlist_ops::clear_loaded_media_state(&player.state);
                    }
                    _ => crate::playlist_ops::clear_loaded_media_state(&player.state),
                }
                assert!(!crate::playback::switch_private_session(&player.state));
                player.library.resume_queue(None);
                player.settle();
                assert!(!player.document().exists());
                assert!(!player.state.borrow().queue_resume.has_public_local());
                match action {
                    "toggle" => {
                        assert_eq!(generation, player.state.borrow().source_generation);
                        assert_eq!(player.stream(), original);
                        assert!(!player.playback().paused);
                    }
                    "sign out" | "switch account" | "replace account" | "clear" => {
                        assert!(player.state.borrow().current_url.is_none());
                        player.close();
                        let restarted = Player::plain_start(folder.path());
                        restarted.sign_in(&server);
                        assert!(restarted.state.borrow().current_url.is_none());
                        assert!(!restarted.document().exists());
                    }
                    _ => {
                        player.until("paused return", || {
                            player.playback().paused && player.playback().time_pos.is_some()
                        });
                        assert_ne!(player.stream(), original);
                        assert!(okp_core::jellyfin::is_saved_playlist_stream(
                            &player.stream()
                        ));
                        assert_eq!(
                            player.state.borrow().lanes.active() == MediaLane::Music,
                            music
                        );
                    }
                }
            }
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_jellyfin_held_eof_returns_paused_with_a_fresh_grant() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let original = player.open(FILM);
        player.until("the film plays at its public place", || {
            player.playback().time_pos.is_some_and(|time| time > 60.2)
        });
        {
            let mut state = player.state.borrow_mut();
            state.media_load_state = network_media::MediaLoadState::Playing;
            state.playlist.set_auto_advance(false);
            state
                .mpv
                .as_ref()
                .unwrap()
                .command_async_with_userdata(&["set", "keep-open", "always"], 0)
                .unwrap();
        }
        let place = crate::queue_resume::place_to_keep(player.state.borrow().mpv.as_ref().unwrap())
            .unwrap();
        assert!(crate::playback::switch_private_session(&player.state));
        assert!(crate::playback::seek_absolute(&player.state, LENGTH - 1.0));
        player.until("the film is held at EOF", || {
            player
                .state
                .borrow()
                .mpv
                .as_ref()
                .unwrap()
                .observed_end()
                .is_some()
                && player.playback().paused
        });

        assert!(!crate::playback::switch_private_session(&player.state));
        player.library.resume_queue(None);
        player.until("paused at the public place with a new grant", || {
            player.paused_at(place) && player.stream() != original
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_jellyfin_sign_out_returns_the_local_queue() {
    on_gtk_thread(|| {
        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let stream = player.open(FILM);
        let local = ["first.wav", "second.wav"].map(|name| {
            let path = folder.path().join(name);
            fs::write(&path, wav(LENGTH as u32)).unwrap();
            PlaylistItem::Local(path)
        });
        assert!(crate::music_lane::start_lane(
            &player.state,
            MediaLane::Video,
            vec![
                local[0].clone(),
                PlaylistItem::Url(stream),
                local[1].clone()
            ],
            0,
            35.0,
        ));
        player.until("the local file plays at its public place", || {
            player
                .playback()
                .time_pos
                .is_some_and(|time| (34.0..40.0).contains(&time))
        });
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        assert!(crate::playback::switch_private_session(&player.state));
        player.play_song("guest.wav");
        player.library.sign_out();
        player.settle();
        assert!(!crate::playback::switch_private_session(&player.state));

        player.until("local playback returns paused at its public place", || {
            let state = player.state.borrow();
            state.playlist.list().items() == local
                && state.playlist.list().current_index() == Some(0)
                && state.mpv.as_ref().is_some_and(|mpv| {
                    let playback = mpv.observed_playback_state();
                    playback.paused
                        && playback
                            .time_pos
                            .is_some_and(|time| (34.0..40.0).contains(&time))
                })
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_1899_sign_out_leaves_the_youtube_page_waiting_for_play() {
    use okp_core::queue_resume::{self, Slot};

    on_gtk_thread(|| {
        let server = server();
        for exits_private in [true, false] {
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let stream = PlaylistItem::Url(player.open(FILM));
            player.until("the Jellyfin film plays", || {
                player.playback().time_pos.is_some_and(|time| time > 60.2)
            });
            let local = folder.path().join("first.wav");
            fs::write(&local, wav(5)).unwrap();
            let kept = [
                PlaylistItem::Local(local),
                PlaylistItem::Url("https://www.youtube.com/watch?v=SameVideo01".into()),
            ];
            {
                let list = Playlist::from_items(
                    vec![kept[0].clone(), stream.clone(), kept[1].clone()],
                    Some(&stream),
                    false,
                );
                let mut state = player.state.borrow_mut();
                state.playlist.restore_public_local(list);
                state.media_load_state = network_media::MediaLoadState::Playing;
            }
            assert!(crate::playback::switch_private_session(&player.state));
            player.until("the public Jellyfin checkpoint is published", || {
                player.document().exists()
            });
            player.library.sign_out();
            player.until("the successor checkpoint is published", || {
                queue_resume::latest(folder.path()) == Some(Slot::YouTube)
            });
            assert!(!player.document().exists());
            let saved = queue_resume::waiting(folder.path(), Slot::YouTube)
                .unwrap()
                .unwrap()
                .read()
                .unwrap()
                .unwrap();
            assert_eq!(saved.position, 0.0);
            let mut restored = Playlist::default();
            assert!(saved.restore_rows(&mut restored, Vec::new()));
            assert_eq!(restored.items(), kept);
            assert_eq!(restored.current_index(), Some(1));

            let assert_waiting = |player: &Player| {
                let state = player.state.borrow();
                assert!(crate::queue_resume::page_waits(&state));
                assert!(state.queue_resume.waits_for_play(&kept[1]));
                assert_eq!(state.queue_resume.place_of(&kept[1]), Some(0.0));
                assert_eq!(state.playlist.list().items(), kept);
                assert_eq!(state.playlist.list().current_index(), Some(1));
                assert!(!state.url_resolver.is_resolving());
            };
            if exits_private {
                assert!(!crate::playback::switch_private_session(&player.state));
                player.settle();
                assert_waiting(&player);
                player.close();
            } else {
                drop(player); // Relaunch from the checkpoint published during Private Session.
            }
            let restarted = Player::plain_start(folder.path());
            restarted.until("the YouTube page waits after relaunch", || {
                poll_queue_resume(&restarted.state);
                crate::queue_resume::page_waits(&restarted.state.borrow())
            });
            assert_waiting(&restarted);
        }
    });
}

fn sign_out_from_playing_film(shuffled: bool) {
    on_gtk_thread(move || {
        use okp_core::playlist::{Playlist, RepeatMode};

        let server = server();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let stream = PlaylistItem::Url(player.open(FILM));
        player.until("the Jellyfin film is playing at its public place", || {
            player.playback().time_pos.is_some_and(|time| time > 60.2)
        });
        let local = ["first.wav", "second.wav"].map(|name| {
            let path = folder.path().join(name);
            fs::write(&path, wav(5)).unwrap();
            PlaylistItem::Local(path)
        });
        let mut list = Playlist::from_items(
            vec![local[0].clone(), stream.clone(), local[1].clone()],
            Some(&stream),
            false,
        );
        if shuffled {
            list.restore_shuffle(vec![0, 2, 1]);
        }
        list.set_repeat(RepeatMode::One);
        {
            let mut state = player.state.borrow_mut();
            state.playlist.restore_public_local(list);
            state.media_load_state = network_media::MediaLoadState::Playing;
        }
        assert!(crate::playback::switch_private_session(&player.state));
        assert!(player.state.borrow().queue_resume.has_public_local());
        player.library.sign_out();
        player.settle();
        assert!(!crate::playback::switch_private_session(&player.state));

        player.until("the next local row is loaded and paused at zero", || {
            let state = player.state.borrow();
            let list = state.playlist.list();
            list.items() == local
                && list.current_index() == Some(usize::from(!shuffled))
                && state.mpv.as_ref().is_some_and(|mpv| {
                    let playback = mpv.observed_playback_state();
                    playback.paused && playback.time_pos.is_some_and(|time| time.abs() < 0.1)
                })
        });
        let state = player.state.borrow();
        assert_eq!(
            state.playlist.list().shuffled_order(),
            shuffled.then_some([0, 1].as_slice())
        );
        assert_eq!(state.playlist.list().repeat(), RepeatMode::One);
        assert!(!player.document().exists());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_sign_out_from_playing_film_returns_paused_in_linear_order() {
    sign_out_from_playing_film(false);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_sign_out_from_playing_film_returns_paused_in_shuffle_order() {
    sign_out_from_playing_film(true);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_jellyfin_playback_seek_and_quit_send_no_places_with_sync_enabled() {
    on_gtk_thread(|| {
        for music in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player
                .library
                .send(json!({"action":"consent","enabled":true}), |_, reply| {
                    assert_eq!(reply["sync"], true, "{reply}");
                });
            player.settle();
            let original = if music {
                player.play_album()
            } else {
                player.open(FILM)
            };
            let toast = crate::StatusToast::new();
            player.plays_on(&toast, 0.2);
            player.poll_at(15.0);
            let before = server.host.lines.lock().unwrap().len();
            assert!(crate::playback::switch_private_session(&player.state));
            player.plays_on(&toast, 0.6);
            player.poll_at(30.0);
            assert!(crate::playback::seek_absolute(&player.state, 45.0));
            player.plays_on(&toast, 45.2);
            player.poll_at(45.2);
            assert_eq!(player.stream(), original);
            if let Some(writer) = player.library.finish_viewing() {
                writer.join().unwrap();
            }
            player.close();
            for line in &server.host.lines.lock().unwrap()[before..] {
                assert!(
                    !line.contains("/Sessions/Playing") && !line.contains("/UserData"),
                    "{line}"
                );
            }
        }
    });
}

fn sharing_film(server: &Server, folder: &Path) -> Player {
    let player = Player::plain_start(folder);
    player.sign_in(server);
    player
        .library
        .send(json!({"action":"consent","enabled":true}), |_, reply| {
            assert_eq!(reply["sync"], true, "{reply}");
        });
    player.settle();
    player.open(FILM);
    player.until("the film plays", || player.playback().time_pos.is_some());
    player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    player.poll_at(30.0);
    assert!(player.library.viewing.follows(&player.stream()));
    assert!(
        server
            .host
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("/UserData"))
    );
    server.host.lines.lock().unwrap().clear();
    player
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_1899_immediate_close_or_end_needs_no_engine_poll() {
    on_gtk_thread(|| {
        for end in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = sharing_film(&server, folder.path());
            let stream = player.stream();
            assert!(crate::playback::switch_private_session(&player.state));
            if end {
                player.library.cut_short(&stream, 45.0);
                player.library.reached_end(&stream);
                player.settle();
            }
            if let Some(writer) = player.library.finish_viewing() {
                writer.join().unwrap();
            }
            player.close();
            let lines = server.host.lines.lock().unwrap();
            assert!(
                !lines
                    .iter()
                    .any(|line| line.contains("/Sessions/Playing") || line.contains("/UserData")),
                "{lines:?}"
            );
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_1899_switch_cancels_a_stop_while_the_client_is_busy() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = sharing_film(&server, folder.path());
        server.host.slow.store(true, Ordering::SeqCst);
        player.library.reached_end(&player.stream());
        player.until("stop is revalidating", || {
            server
                .host
                .lines
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("/PlaybackInfo"))
        });
        assert!(crate::playback::switch_private_session(&player.state));
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_1899_first_library_choice_is_private_without_an_engine_poll() {
    on_gtk_thread(|| {
        for music in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = sharing_film(&server, folder.path());
            assert!(crate::playback::switch_private_session(&player.state));
            player.library.send(
                json!({"action":"search","query":"Harbour","browse":true}),
                |_, reply| {
                    assert_eq!(reply["items"][0]["title"], "Harbour", "{reply}");
                },
            );
            player.settle();
            assert!(
                server
                    .host
                    .lines
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.contains("enableUserData=false")
                        && line.contains("searchTerm=Harbour"))
            );
            let stream = if music {
                player.play_album()
            } else {
                player.open(OTHER)
            };
            assert!(okp_core::jellyfin::resume_pin(&stream).is_none());
            server.never_heard_of_playback();
            assert!(
                !server
                    .host
                    .lines
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.contains("enableUserData=true"))
            );
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn private_1899_expired_account_cannot_leave_its_checkpoint_for_the_next_user() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = sharing_film(&server, folder.path());
        assert!(crate::playback::switch_private_session(&player.state));
        player.until("public checkpoint", || player.document().exists());
        server.host.expired.store(true, Ordering::SeqCst);
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        player.settle();
        assert!(!player.library.is_signed_in());
        server.host.expired.store(false, Ordering::SeqCst);
        server.host.account.store(2, Ordering::SeqCst);
        player.sign_in(&server);
        assert!(!player.state.borrow().queue_resume.has_public_local());
        assert!(!player.document().exists());
        assert!(!crate::playback::switch_private_session(&player.state));
        player.library.resume_queue(None);
        player.settle();
        assert!(player.state.borrow().current_url.is_none());
        player.close();
        assert!(!folder.path().join(DOCUMENT).exists());
    });
}
