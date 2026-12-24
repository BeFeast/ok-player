//! A film of the library that played when the window closed comes back in the next start (#1476).

use super::*;
use crate::queue_resume::{begin_queue_resume, poll_queue_resume, save_queue_for_next_start};

const DOCUMENT: &str = "queue-resume-jellyfin.json";

impl Player {
    /// A start of the player that nobody signed in yet, with its engine.
    fn plain_start(folder: &Path) -> Self {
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
    fn shows_the_film(&self) -> String {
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

    fn playback(&self) -> PlaybackState {
        let state = self.state.borrow();
        state.mpv.as_ref().unwrap().observed_playback_state()
    }

    fn paused_at(&self, place: f64) -> bool {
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

    fn close(self) {
        if let Some(writer) = save_queue_for_next_start(&self.state, WAIT) {
            writer.join().unwrap();
        }
        self.state.borrow_mut().mpv.take();
    }

    /// Watch the film up to 60 seconds and close the window. A file is next.
    fn watched(server: &Server, folder: &Path) -> f64 {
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
        assert_eq!(player.told("Sign in to Jellyfin"), 2);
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

        // A song parks it. Its address opens again.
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
