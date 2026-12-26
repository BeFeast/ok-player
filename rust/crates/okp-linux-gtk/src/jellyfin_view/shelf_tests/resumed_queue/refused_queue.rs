//! What a refusal leaves of the queue it met, and of the clicks around it (#1636): only the refused
//! songs go, the others keep their order, and the next one that is open follows.

use super::album_places::{RECORD, SPARE, many_albums, refuse, three_libraries};
use super::*;

mod failed_row;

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
        Self::in_session(false, rows)
    }

    /// Played in a private session, which goes on, or not.
    fn in_session(private: bool, rows: [&str; 3]) -> Self {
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
        crate::playback::set_private_session(&mut player.state.borrow_mut(), private);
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
            PlaylistItem::Url(url) => {
                okp_core::jellyfin::direct_play_title(url).unwrap_or_else(|| url.clone())
            }
            PlaylistItem::Local(path) => path.display().to_string(),
        };
        items.iter().map(title).collect()
    }

    /// Put `item` after the song in front.
    fn add_next(&self, item: PlaylistItem) {
        let mut state = self.player.state.borrow_mut();
        let current = state.playlist.list().current().cloned();
        let mode = QueueInsertMode::PlayNext;
        let outcome = state.playlist.queue(vec![item], mode, current.as_ref());
        assert!(matches!(outcome, QueueOutcome::Queued(1)));
    }

    /// A sound on the web, not of the library.
    fn clip(&self) -> String {
        format!("{}/Audio/clip.wav", self.server.url)
    }

    /// What History has of `source`, in words.
    fn in_history(&self, source: &PlaylistItem) -> Option<String> {
        let state = self.player.state.borrow();
        let rows = state.history.search_including_missing("");
        let row = rows.iter().find(|row| row.path == source.history_key());
        row.map(|row| format!("{row:?}"))
    }

    /// The engine has the row in front, and the window's poll tells History so.
    fn is_loaded(&self, paused: bool) {
        let state = &self.player.state;
        let late = Instant::now() + WAIT - Duration::from_secs(5);
        self.player.until("the row is loaded", || {
            let playback = self.player.playback();
            let state = state.borrow();
            let is_loaded = playback.time_pos.is_some()
                && playback.duration.is_some()
                && playback.paused == paused;
            assert!(
                is_loaded || Instant::now() < late,
                "paused {paused}: {playback:?} {:?} {:?} {:?} {:?}",
                state.current_url,
                state.current_file,
                state.media_load_state,
                state.playlist.list().current()
            );
            is_loaded
        });
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        crate::playlist_ops::history_media_loaded(state);
        crate::playlist_ops::refresh_history(state);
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
        crate::music_lane::jump_music(state, 1);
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

/// Nobody chose what waits, so History learns of it when the viewer presses Play.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_waits_after_a_refusal_is_not_in_history_before_it_plays() {
    on_gtk_thread(|| {
        let kinds = ["removed", "private before", "watched", "new file"];
        // Set aside under a film and brought back before it plays, or not.
        for (what, away) in kinds
            .into_iter()
            .flat_map(|what| [(what, false), (what, true)])
        {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            let local = matches!(what, "watched" | "new file");
            let item = if local {
                let path = queue.player.folder.join("waits.wav");
                fs::write(&path, wav(LENGTH as u32)).unwrap();
                PlaylistItem::Local(path)
            } else {
                PlaylistItem::Url(queue.clip())
            };
            {
                let mut state = state.borrow_mut();
                let title = okp_core::nfo_metadata::HistoryTitleUpdate::Preserve;
                match what {
                    "removed" => {
                        let history = &mut state.history;
                        history.record_source_with_title(&item, 9.0, LENGTH, false, false, title);
                        history.remove_source_persisted(&item, false).unwrap();
                    }
                    "private before" => state.history.suppress_private(&item),
                    "new file" => {}
                    _ => {
                        let history = &mut state.history;
                        history.record_source_with_title(&item, LENGTH, LENGTH, true, false, title);
                    }
                }
                state.playlist.set_auto_advance(false);
            }
            queue.add_next(item.clone());
            let before = queue.in_history(&item);
            assert_eq!(before.is_none(), what != "watched");
            queue.refuse();
            queue.is_loaded(true);
            assert!(state.borrow().history.awaiting_play(), "{what}");
            assert_eq!(queue.in_history(&item), before, "{what}: nobody opened it");
            if what == "private before" {
                assert!(state.borrow().history.is_source_suppressed(&item));
            }
            crate::playback::set_playback_speed_from_ui(state, 1.5);
            queue.player.until("the engine is faster", || {
                let state = state.borrow();
                state.mpv.as_ref().unwrap().observed_speed() == 1.5
            });
            if away {
                queue.player.open_local("film.mkv");
                let lanes = (MediaLane::Video, Some(MediaLane::Music));
                assert_eq!(queue.player.lanes(), lanes);
                // The engine takes a local file from its queue, and the way back does not wait there.
                queue.player.until("the engine left the row", || {
                    queue.player.playback().time_pos.is_none()
                });
                queue.player.return_to_film(); // the pill, and here it brings the music back
                queue.is_loaded(true);
                assert!(
                    state.borrow().history.awaiting_play(),
                    "{what}: still nobody"
                );
                assert_eq!(queue.in_history(&item), before, "{what}: it was only away");
                let applied = state.borrow_mut().pending_preferences.take();
                let speed = applied.and_then(|(_, choices)| choices.speed);
                assert_eq!(speed, Some(1.5), "{what}: as the viewer left it");
            }
            crate::playlist_ops::refresh_history(state);
            assert!(!crate::playlist_ops::may_capture_url_poster(
                &state.borrow()
            ));
            let kept = state.borrow().kept_pictures.is_some();
            assert_eq!(kept, what == "watched", "{what}: a picture is a trace too");
            // It is left as it is, and not played.
            crate::playlist_ops::save_current_progress(state);
            assert_eq!(queue.in_history(&item), before, "{what}");

            crate::playback::toggle_play_pause(state);
            queue.is_loaded(false);
            assert!(!state.borrow().history.awaiting_play(), "{what}");
            let listed = queue.in_history(&item).is_some();
            assert!(listed || local, "{what}: from the moment it plays");
            queue.player.until("it plays", || {
                queue
                    .player
                    .playback()
                    .time_pos
                    .is_some_and(|time| time > 0.2)
            });
            crate::playlist_ops::refresh_history(state);
            crate::playlist_ops::save_current_progress(state);
            let after = queue.in_history(&item);
            assert!(after.is_some() && after != before, "{what}: {after:?}");
            let kept = {
                let state = state.borrow();
                state.history.playback_preferences_for_source(&item)
            };
            assert_eq!(kept.and_then(|kept| kept.speed), Some(1.5), "{what}");
            crate::playlist_ops::refresh_history(state);
            assert_eq!(state.borrow().kept_pictures.is_some(), local, "{what}");
        }
    });
}

/// Subtitles turned off for the row that waits stay off along the queue. What a private session
/// turned off is gone when the viewer opens the same files after it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_track_chosen_in_private_for_a_waiting_row_goes_no_further() {
    on_gtk_thread(|| {
        for private in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let state = &queue.player.state;
            let clip = PlaylistItem::Url(queue.clip());
            queue.add_next(clip.clone());
            state.borrow_mut().playlist.set_auto_advance(false);
            queue.refuse();
            queue.is_loaded(true);
            assert!(state.borrow().history.awaiting_play());
            crate::playback::set_private_session(&mut state.borrow_mut(), private);
            let slot = okp_core::hand_picked_tracks::TrackSlot::Subtitle;
            assert!(crate::file_choices::pick_track(state, slot, None));
            crate::playback::set_private_session(&mut state.borrow_mut(), false);
            assert_eq!(queue.in_history(&clip), None);

            let given = || {
                let given = state.borrow_mut().pending_preferences.take();
                given.and_then(|(_, choices)| choices.subtitle_enabled)
            };
            let stored = || {
                let state = state.borrow();
                let stored = state.history.playback_preferences_for_source(&clip);
                stored.and_then(|choices| choices.subtitle_enabled)
            };
            if !private {
                assert!(crate::playlist_ops::navigate_playlist(state, 1));
                assert_eq!(queue.current().as_deref(), Some(SECOND));
                queue.is_loaded(false);
                assert_eq!(given(), Some(false));
                assert_eq!(stored(), None, "nobody has played it");
                continue;
            }
            // What was queued by then stays of that session. This is the viewer's own again.
            let file = queue.player.folder.join("a file.wav");
            fs::write(&file, wav(LENGTH as u32)).unwrap();
            let rows = vec![clip.clone(), PlaylistItem::Local(file)];
            assert!(crate::playlist_ops::play_list(state, rows));
            queue.is_loaded(false);
            assert_eq!((given(), stored()), (None, None));
            assert!(crate::playlist_ops::navigate_playlist(state, 1));
            queue.is_loaded(false);
            assert_eq!((given(), stored()), (None, None));
        }
    });
}

/// The next row names the time it starts at. It is a step in the queue, and not something else that
/// was opened.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_next_row_with_a_start_time_stays_in_its_queue() {
    on_gtk_thread(|| {
        for by in ["a refusal", "next", "the end"] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let row = format!("{}#t=30", queue.clip());
            queue.add_next(PlaylistItem::Url(row.clone()));
            let state = &queue.player.state;
            match by {
                "a refusal" => queue.refuse(),
                "next" => assert!(crate::playlist_ops::navigate_playlist(state, 1)),
                _ => assert!(crate::playlist_ops::advance_playlist_on_eof(state)),
            }
            assert_eq!(queue.player.lanes(), (MediaLane::Music, None), "{by}");
            let mut rows = vec![row.as_str(), SECOND, THIRD];
            if by != "a refusal" {
                rows.insert(0, REFUSED);
            }
            assert_eq!(queue.rows(), rows, "{by}");
            assert_eq!(queue.current(), Some(row), "{by}");
            // The window's poll moves there once the row is loaded.
            let start = state
                .borrow()
                .pending_resume
                .map(|resume| resume.target.seconds);
            assert_eq!(start, Some(30.0), "{by}");
        }
    });
}

/// The same in the queue of a private session that is over: it stays private.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_next_row_with_a_start_time_stays_as_private_as_its_queue() {
    on_gtk_thread(|| {
        for by in ["a refusal", "next", "the end"] {
            let queue = Queue::in_session(true, [REFUSED, SECOND, THIRD]);
            queue.add_next(PlaylistItem::Url(format!("{}#t=30", queue.clip())));
            let state = &queue.player.state;
            crate::playback::set_private_session(&mut state.borrow_mut(), false);
            assert!(state.borrow().playlist.is_private());
            match by {
                "a refusal" => queue.refuse(),
                "next" => assert!(crate::playlist_ops::navigate_playlist(state, 1)),
                _ => assert!(crate::playlist_ops::advance_playlist_on_eof(state)),
            }
            queue.is_loaded(false);
            assert_eq!(queue.player.stream(), queue.clip(), "{by}");
            assert!(crate::playlist_ops::names_nothing(&state.borrow()), "{by}");
            crate::playlist_ops::save_current_progress(state);
            let written = queue.in_history(&PlaylistItem::Url(queue.clip()));
            assert_eq!(written, None, "{by}");
        }
    });
}

/// Up Next holds the video with a start time, and the viewer opens it from somewhere else: the album
/// is set aside, as for any other video.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_video_opened_from_elsewhere_sets_the_album_aside_though_its_row_has_a_start_time() {
    on_gtk_thread(|| {
        for start in ["", "#t=60"] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let row = format!("{}#t=30", queue.clip());
            queue.add_next(PlaylistItem::Url(row.clone()));
            let state = &queue.player.state;
            crate::playlist_ops::load_media_url(state, format!("{}{start}", queue.clip()));
            let lanes = (MediaLane::Video, Some(MediaLane::Music));
            assert_eq!(queue.player.lanes(), lanes, "{start}");
            assert_eq!(queue.player.stream(), queue.clip());

            queue.player.return_to_film(); // the pill, and here it brings the album back
            queue.player.settle();
            assert_eq!(queue.player.lanes().0, MediaLane::Music);
            let rows = [REFUSED, row.as_str(), SECOND, THIRD];
            assert_eq!(queue.rows(), rows, "{start}");
            assert_eq!(queue.current().as_deref(), Some(REFUSED));
        }
    });
}

/// The next row would wait, but it does not open at all. The viewer has paused nothing.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_next_row_that_fails_at_once_leaves_no_pause_behind() {
    on_gtk_thread(|| {
        for paused in [false, true] {
            let queue = Queue::of([REFUSED, SECOND, THIRD]);
            let page = "https://www.youtube.com/watch?v=SameVideo01";
            queue.add_next(PlaylistItem::Url(page.to_owned()));
            let state = &queue.player.state;
            {
                let mut state = state.borrow_mut();
                let missing = okp_core::url_resolver::UrlResolverMode::Missing;
                state.url_resolver.configure(missing, None, None).unwrap();
                state.playlist.set_auto_advance(false);
            }
            if paused {
                crate::playback::toggle_play_pause(state);
                queue
                    .player
                    .until("it is paused", || queue.player.playback().paused);
            }
            queue.refuse();
            assert_eq!(queue.current().as_deref(), Some(page));
            let failed = network_media::MediaLoadState::Failed;
            assert_eq!(state.borrow().media_load_state, failed);
            assert!(crate::playlist_ops::navigate_playlist(state, 1));
            assert_eq!(queue.current().as_deref(), Some(SECOND));
            queue.is_in_front(!paused);
        }
    });
}
