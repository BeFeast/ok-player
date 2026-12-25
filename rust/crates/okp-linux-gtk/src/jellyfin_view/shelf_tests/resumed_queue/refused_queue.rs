//! What a refusal leaves of the queue it met, and of the clicks around it (#1636): only the refused
//! songs go, the others keep their order, and the next one that is open follows.

use super::album_places::{RECORD, SPARE, many_albums, refuse, three_libraries};
use super::*;

const REFUSED: &str = "A Song";
const SECOND: &str = "Another Song";
const THIRD: &str = "A Third Song";

/// The Music page plays `rows` in this order, and the one of the album that will be refused is the
/// current row.
struct Queue {
    server: Server,
    player: Player,
    music: Rc<crate::music_view::MusicSurface>,
    _folder: tempfile::TempDir,
}

impl Queue {
    fn of(rows: [&str; 3]) -> Self {
        let server = three_libraries();
        let song =
            |id: &str, name: &str| json!({"Id":id,"Name":name,"Type":"Audio","AlbumId":RECORD});
        server.host.folders.lock().unwrap().insert(
            RECORD.to_owned(),
            vec![song(OTHER_SONG, SECOND), song(THIRD_SONG, THIRD)],
        );
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.sign_in(&server);
        music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
        player.settle();
        player.is_on_screen(&player.stream());
        music.play_remote_album(&player.album(RECORD).unwrap(), 0, false, true);
        player.settle();
        let place = rows.iter().position(|row| *row == REFUSED).unwrap();
        player.state.borrow_mut().playlist.reorder(0, place);
        let queue = Self {
            server,
            player,
            music,
            _folder: folder,
        };
        assert_eq!(queue.rows(), rows);
        assert_eq!(queue.current().as_deref(), Some(REFUSED));
        queue
    }

    fn titles(items: &[PlaylistItem]) -> Vec<String> {
        let title = |item: &PlaylistItem| match item {
            PlaylistItem::Url(url) => okp_core::jellyfin::direct_play_title(url),
            PlaylistItem::Local(path) => Some(path.display().to_string()),
        };
        items.iter().map(|item| title(item).unwrap()).collect()
    }

    fn rows(&self) -> Vec<String> {
        Self::titles(self.player.state.borrow().playlist.list().items())
    }

    fn current(&self) -> Option<String> {
        let state = self.player.state.borrow();
        let current = state.playlist.list().current().cloned();
        current.map(|row| Self::titles(&[row]).remove(0))
    }

    /// The viewer opens the library of the song in front, and the server refuses it.
    fn refuse(&self) {
        refuse(&self.server, &[MUSIC]);
        self.player.library.open_root(MUSIC);
        self.player.settle();
        self.music.update();
    }

    /// The current row is loaded, and it plays or waits at its start.
    fn is_in_front(&self, plays: bool) {
        let stream = self.player.stream();
        let current = self
            .player
            .state
            .borrow()
            .playlist
            .list()
            .current()
            .cloned();
        assert_eq!(current, Some(PlaylistItem::Url(stream)));
        self.player.until("the row is loaded", || {
            let playback = self.player.playback();
            playback.time_pos.is_some() && playback.paused != plays
        });
        assert_eq!(self.player.lanes().0, MediaLane::Music);
        assert!(self.player.state.borrow().lanes.is_loaded());
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refused_song_leaves_the_others_in_up_next_and_the_next_one_follows() {
    type Set = fn(&mut okp_session::playlist::SessionPlaylist);
    let as_it_is: Set = |_| {};
    let alone: Set = |list| {
        list.set_auto_advance(false);
    };
    let again: Set = |list| {
        list.set_repeat(RepeatMode::One);
    };
    let all: Set = |list| {
        list.set_repeat(RepeatMode::All);
    };
    on_gtk_thread(move || {
        let first = [REFUSED, SECOND, THIRD];
        let last = [SECOND, THIRD, REFUSED];
        for (what, set, rows, plays) in [
            ("in the middle of it", as_it_is, first, true),
            ("songs do not follow by themselves", alone, first, false),
            ("the last one", as_it_is, last, false),
            ("the last one, and all repeat", all, last, true),
            ("one song repeats", again, first, true),
            ("one song repeats, the last", again, last, true),
        ] {
            let queue = Queue::of(rows);
            set(&mut queue.player.state.borrow_mut().playlist);
            queue.refuse();
            assert_eq!(queue.rows(), [SECOND, THIRD], "{what}");
            assert_eq!(queue.current().as_deref(), Some(SECOND), "{what}");
            queue.is_in_front(plays);
            let named = queue.music.queue_text();
            for row in [SECOND, THIRD] {
                assert!(named.contains(&row.to_owned()), "{what}: {named:?}");
            }
            assert!(!named.contains(&REFUSED.to_owned()), "{what}");
        }
    });
}

/// The songs that were heard do not come again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refusal_draws_no_new_shuffled_order() {
    on_gtk_thread(|| {
        let queue = Queue::of([REFUSED, SECOND, THIRD]);
        let state = &queue.player.state;
        assert!(crate::music_lane::jump_music(state, 1));
        assert_eq!(queue.current().as_deref(), Some(SECOND));
        // An order in which the refused song is the second of three.
        let drawn = (1..100).any(|seed| {
            let mut state = state.borrow_mut();
            state.playlist.reshuffle(true, seed);
            let next = state.playlist.list().peek_next().cloned().unwrap();
            Queue::titles(&[next]) == [REFUSED]
        });
        assert!(drawn);
        assert!(crate::playlist_ops::advance_playlist_on_eof(state));
        assert_eq!(queue.current().as_deref(), Some(REFUSED));
        queue.player.is_on_screen(&queue.player.stream());
        queue.refuse();
        assert_eq!(queue.current().as_deref(), Some(THIRD));
        queue.is_in_front(true);
        let state = state.borrow();
        assert_eq!(state.playlist.list().peek_next(), None, "it was heard");
    });
}

/// The album is set aside under a film, with songs before and after the refused one.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_return_pill_goes_on_after_the_refused_song() {
    on_gtk_thread(|| {
        let queue = Queue::of([SECOND, REFUSED, THIRD]);
        let film = queue.player.open_local("film.mkv");
        assert!(queue.player.plays(&film));
        queue.refuse();
        let state = queue.player.state.borrow();
        let parked = state.lanes.parked().unwrap();
        let list = parked.queue.list();
        assert_eq!(Queue::titles(list.items()), [SECOND, THIRD]);
        assert_eq!(list.current_index(), Some(1));
        assert_eq!((parked.title.as_str(), parked.position), (THIRD, 0.0));
    });
}

/// A folder was dropped on the window and is still being read as the song is refused.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_was_dropped_before_the_refusal_still_opens() {
    on_gtk_thread(|| {
        for alone in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            if alone {
                let songs = [SECOND, THIRD];
                let rest = |item: &PlaylistItem| {
                    songs.contains(&Queue::titles(std::slice::from_ref(item))[0].as_str())
                };
                let mut state = queue.player.state.borrow_mut();
                state.playlist.remove_unavailable_matching(rest);
            }
            let films = queue.player.folder.join("films");
            fs::create_dir(&films).unwrap();
            let film = films.join("film.mkv");
            fs::write(&film, b"media").unwrap();
            // The shell takes what was read at its next poll, and there is none before the refusal.
            let state = &queue.player.state;
            assert!(crate::dialogs::open_selected_local_paths(
                state,
                vec![films],
                "Nothing to play"
            ));
            assert!(state.borrow().playlist.is_opening());
            queue.refuse();
            assert!(state.borrow().playlist.is_opening(), "{alone}");
            if !alone {
                assert_eq!(queue.current().as_deref(), Some(SECOND));
            }
            queue.player.until("the folder opens", || {
                crate::playlist_ops::poll_playlist(state);
                queue.player.plays(&film)
            });
        }
    });
}

/// "Load more" is clicked twice, or after a folder, while the policy that is due is on its way.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_click_waits_for_the_same_policy() {
    on_gtk_thread(|| {
        for first_a_folder in [false, true] {
            let server = many_albums();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.open_root(MUSIC);
            player.settle();
            let album = player.library.model.borrow().path[0].entries[0].clone();
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            server.host.away.store(false, Ordering::SeqCst);
            if first_a_folder {
                player.library.open_folder(&album);
            } else {
                player.library.more_button.emit_clicked();
            }
            assert_eq!(player.library.policy_sent.get(), Some(false));
            player.library.more_button.emit_clicked();
            player.settle();
            assert_eq!(player.path(), ["Music"], "{first_a_folder}");
            assert_eq!(player.listed(), 36);
        }
    });
}

/// The viewer stays in the library after a refusal. The notice is about that album only.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_notice_of_a_refusal_goes_with_the_next_click() {
    on_gtk_thread(|| {
        let server = three_libraries();
        refuse(&server, &[SPARE]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        for by in ["a folder", "a film"] {
            player.library.open_root(MUSIC);
            player.settle();
            let entry = |id: &str| json!({"id":id,"title":"An album","folder":true});
            player.library.open_folder(&entry(SPARE));
            player.settle();
            assert_eq!(player.path(), ["Music"]);
            assert!(player.library.notice.is_visible(), "{by}");
            match by {
                "a folder" => player.library.open_folder(&entry(ALBUM)),
                _ => {
                    let film = json!({"id":FILM,"title":"A film"});
                    player.library.open_details(film, FILM.to_owned(), 0.0);
                }
            }
            player.settle();
            assert!(!player.library.notice.is_visible(), "{by}");
        }
        // Something else was refused while an album is open.
        player.library.open_root(MUSIC);
        player.settle();
        let album = json!({"id":ALBUM,"title":"An album","folder":true});
        player.library.open_folder(&album);
        player.settle();
        player.library.set_notice(Some("It was refused."));
        player.library.back();
        assert_eq!(player.path(), ["Music"]);
        assert!(!player.library.notice.is_visible());
    });
}
