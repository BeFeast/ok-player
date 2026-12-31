//! Additions during a library open (#1664) and automatic steps in a saved queue (#1667).
use super::*;
use crate::playlist_ops::{advance_playlist_on_eof, navigate_playlist, queue_playlist_items};

fn add_during_open(film: bool) {
    let server = two_films_and_an_album();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::plain_start(folder.path());
    player.sign_in(&server);
    if film {
        player.open(FILM);
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
    } else {
        player.play_album();
        player.play_song("first.wav");
        player.ask_for_the_album();
    }
    let path = folder.path().join("added.wav");
    fs::write(&path, wav(5)).unwrap();
    let file = PlaylistItem::Local(path);
    let video = PlaylistItem::Url("https://example.org/video.mp4".into());
    for (item, mode) in [
        (file.clone(), QueueInsertMode::Append),
        (video.clone(), QueueInsertMode::PlayNext),
    ] {
        assert!(matches!(
            queue_playlist_items(&player.state, vec![item], mode),
            QueueOutcome::Queued(1)
        ));
    }
    let PlaylistItem::Url(url) = &video else {
        unreachable!()
    };
    player
        .state
        .borrow_mut()
        .playlist
        .set_url_title(url.clone(), "A video".to_owned());
    let front = player.up_next();
    assert_eq!(front[1..], [video, file]);
    player.settle();
    let opened = player.up_next();
    assert_ne!(front[0], opened[0]);
    assert_eq!(opened[1..], front[1..]);
    assert_eq!(
        player
            .state
            .borrow()
            .playlist
            .entry_title(&opened[1])
            .as_deref(),
        Some("A video")
    );
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn moved_additions_follow_the_new_film_in_their_visible_order() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.open(FILM);
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        let [a, b] =
            ["a", "b"].map(|name| PlaylistItem::Url(format!("https://example.org/{name}.mp4")));
        assert!(matches!(
            queue_playlist_items(
                &player.state,
                vec![a.clone(), b.clone()],
                QueueInsertMode::Append
            ),
            QueueOutcome::Queued(2)
        ));
        assert!(crate::playlist_ops::move_playlist_item(&player.state, 2, 1));
        let front = player.up_next();
        assert_eq!(front[1..], [b, a]);
        player.settle();
        let opened = player.up_next();
        assert_ne!(front[0], opened[0]);
        assert_eq!(opened[1..], front[1..]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn files_and_links_follow_the_new_album() {
    on_gtk_thread(|| add_during_open(false));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn files_and_links_follow_the_new_film() {
    on_gtk_thread(|| add_during_open(true));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_failed_open_accounts_for_the_album_that_had_nowhere_to_go() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.play_album();
        player.close_media();
        server.host.away.store(true, Ordering::SeqCst);
        player.ask_for_the_album();
        player.add_local_album("added.wav");
        player.settle();
        assert!(
            player.last_word().contains("added.wav"),
            "{:?}",
            player.toasts
        );
    });
}

/// Three films of the last start. The first one is back at its place, and paused.
struct SavedFilms {
    player: Player,
    server: Server,
    rows: Vec<PlaylistItem>,
    _folder: tempfile::TempDir,
}

impl SavedFilms {
    fn back() -> Self {
        let server = Server::start(vec![
            film(FILM, "First"),
            film(OTHER, "Second"),
            film(EPISODE, "Third"),
        ]);
        Self::with_server(server)
    }

    fn with_server(server: Server) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let profile = player.library.playlist_profile.borrow().clone().unwrap();
        let rows = [FILM, OTHER, EPISODE].map(|id| {
            let reference = okp_core::queue_resume::JellyfinRef {
                profile: profile.clone(),
                item: id.parse().unwrap(),
                edition: "edit1".to_owned(),
            };
            PlaylistItem::Url(reference.unavailable_row())
        });
        let list = Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        let state = &player.state;
        state.borrow_mut().lanes.started(MediaLane::Video, None);
        crate::queue_resume::wait_for_account(state, rows[0].clone(), 50.0);
        player.settle();
        player.until("the first film is back", || player.paused_at(50.0));
        let films = Self {
            rows: player.up_next(),
            server,
            player,
            _folder: folder,
        };
        films.drain();
        films
    }

    fn drain(&self) {
        let toast = self.player.library.status_toast.borrow().clone().unwrap();
        crate::track_popovers::drain_mpv_events(&self.player.state, &toast);
    }

    fn answers(&self, status: usize) {
        let answer = &self.server.host.playback_status;
        answer.store(status, Ordering::SeqCst);
    }

    /// The queue goes on by itself to the row at `index`, which plays.
    fn goes_on_to(&self, index: usize) {
        assert!(advance_playlist_on_eof(&self.player.state));
        self.player.until("the next film plays", || {
            self.drain();
            let state = self.player.state.borrow();
            state.media_load_state == network_media::MediaLoadState::Playing
        });
        assert_eq!(self.player.stream(), address_of(&self.rows[index]));
    }

    /// The card names the reason, and nothing has left Up Next.
    fn stops_at(&self, index: usize) {
        let failed = network_media::MediaLoadState::Failed;
        self.player.until("the queue stops", || {
            self.drain();
            self.player.state.borrow().media_load_state == failed
        });
        assert_eq!(self.player.stream(), address_of(&self.rows[index]));
        let card = self.player.card();
        assert!(card.contains("not in your Jellyfin library"), "{card}");
        assert_eq!(self.player.up_next(), self.rows);
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn beta_1188_whole_adult_library_keeps_other_libraries_playable() {
    on_gtk_thread(|| {
        const LATE_NIGHT: &str = "00000000000000000000000000000906";
        let root = |id, title| json!({"Id":id,"Name":title,"Type":"CollectionFolder","CollectionType":"movies"});
        let server = Server::start(vec![
            film(FILM, "First"),
            film(OTHER, "Second"),
            film(EPISODE, "Third"),
        ]);
        server.change(OTHER, |item| item["ParentId"] = json!(LATE_NIGHT));
        *server.host.more_views.lock().unwrap() =
            vec![root(MOVIES, "Movies"), root(LATE_NIGHT, "Late Night")];
        let films = SavedFilms::with_server(server);
        films.player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        let before = films.player.library.playlist_profile.borrow().clone();
        let document = films.player.document();
        films.player.close();
        assert!(document.exists());

        let mut adult = root(LATE_NIGHT, "Late Night");
        adult["Tags"] = json!(["Adult"]);
        *films.server.host.more_views.lock().unwrap() = vec![root(MOVIES, "Movies"), adult];
        let player = Player::plain_start(films._folder.path());
        player.shows_the_film();
        player.sign_in(&films.server);
        assert_ne!(*player.library.playlist_profile.borrow(), before);
        let view = player.state.borrow().playlist.queue_view(None);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].title, "First");
        assert_eq!(view.rows[1].title, "Jellyfin item unavailable");
        assert_eq!(view.rows[2].title, "Third");
        player.until("the public film plays", || player.paused_at(50.0));
        let rows = player.up_next();
        let blocked = address_of(&rows[1]);
        assert!(okp_core::jellyfin::DirectStream::open(&blocked).is_none());
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 2));
        player.is_on_screen(&address_of(&rows[2]));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn beta_1188_removing_the_adult_label_restores_playback_after_relaunch() {
    on_gtk_thread(|| {
        const LATE_NIGHT: &str = "00000000000000000000000000000906";
        let root = |id, title| json!({"Id":id,"Name":title,"Type":"CollectionFolder","CollectionType":"movies"});
        let server = Server::start(vec![
            film(FILM, "First"),
            film(OTHER, "Second"),
            film(EPISODE, "Third"),
        ]);
        server.change(OTHER, |item| item["ParentId"] = json!(LATE_NIGHT));
        let unlabelled = vec![root(MOVIES, "Movies"), root(LATE_NIGHT, "Late Night")];
        let mut labelled = unlabelled.clone();
        labelled[1]["Tags"] = json!(["Adult"]);
        *server.host.more_views.lock().unwrap() = labelled;
        let films = SavedFilms::with_server(server);
        let hidden = address_of(&films.rows[1]);
        assert!(okp_core::jellyfin::is_unavailable_playlist_stream(&hidden));
        films.player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        let document = films.player.document();
        films.player.close();
        assert!(document.exists());

        *films.server.host.more_views.lock().unwrap() = unlabelled;
        let player = Player::plain_start(films._folder.path());
        player.shows_the_film();
        player.sign_in(&films.server);
        player.until("the public film is back", || player.paused_at(50.0));
        let view = player.state.borrow().playlist.queue_view(None);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[1].title, "Second");
        assert_eq!(view.rows[1].unavailable_reason, None);
        assert!(navigate_playlist(&player.state, 1));
        player.is_on_screen(&address_of(&player.up_next()[1]));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn beta_1188_next_button_opens_the_row_with_the_next_badge() {
    on_gtk_thread(|| {
        use okp_session::queue::QueueRowState;
        const PRIVATE_FOLDER: &str = "00000000000000000000000000000072";
        let mut second = film(OTHER, "Second");
        second["ParentId"] = json!(PRIVATE_FOLDER);
        let server = Server::start(vec![film(FILM, "First"), second, film(EPISODE, "Third")]);
        *server.host.all_folders.lock().unwrap() = vec![
            json!({"Id":PRIVATE_FOLDER,"Name":"Late Night","Type":"Folder","IsFolder":true,
                "Tags":["Adult"]}),
        ];
        let films = SavedFilms::with_server(server);
        let state = &films.player.state;
        state.borrow_mut().playlist.set_auto_advance(true);
        let view = state.borrow().playlist.queue_view(None);
        assert_eq!(view.current_index, Some(0));
        assert!(view.rows[1].unavailable_reason.is_some());
        assert_eq!(view.rows[2].unavailable_reason, None);
        assert_eq!(view.rows[2].state, QueueRowState::Next);
        let next = address_of(&films.rows[2]);
        crate::playback::step_transport(state, 1);
        assert_eq!(films.player.stream(), next);
        films.player.is_on_screen(&next);
    });
}

/// #1812: the rows that were not opened yet had the name of their address, "Jellyfin".
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_films_of_the_last_start_have_their_titles_once_the_account_is_there() {
    on_gtk_thread(|| {
        let films = SavedFilms::back();
        let shown = || {
            let queue = crate::panels::titled_queue(&films.player.state.borrow())?;
            Some(
                queue
                    .rows
                    .into_iter()
                    .map(|row| row.title)
                    .collect::<Vec<_>>(),
            )
        };
        let titles = ["First", "Second", "Third"].map(str::to_owned);
        assert_eq!(shown(), Some(titles.to_vec()));
        // After Sign out nothing names them any more.
        films.player.library.sign_out();
        films.player.settle();
        let left = shown().unwrap_or_default();
        assert!(left.iter().all(|row| !titles.contains(row)), "{left:?}");
    });
}

fn saved_row(status: usize, automatic: bool) {
    let films = SavedFilms::back();
    let (player, saved) = (&films.player, &films.rows);
    let state = &player.state;
    let drain = || films.drain();
    let second = address_of(&saved[1]);
    assert!(okp_core::jellyfin::is_saved_playlist_stream(&second));
    films.answers(status);
    if automatic {
        assert!(advance_playlist_on_eof(state));
    } else {
        assert!(navigate_playlist(state, 1));
    }
    assert_eq!(player.stream(), second);
    player.until("PlaybackInfo refused the second film", || {
        okp_core::jellyfin::is_unavailable_playlist_stream(&second)
    });
    // An older engine entry's failure cannot use the current ticket's 404.
    crate::playlist_ops::apply_endfile_error(state, -13, None, Some(&address_of(&saved[0])), &[]);
    assert_eq!(player.stream(), second);
    assert_ne!(
        state.borrow().media_load_state,
        network_media::MediaLoadState::Failed
    );
    films.answers(0);
    player.until("the error was handled", || {
        drain();
        let state = state.borrow();
        state.media_load_state == network_media::MediaLoadState::Failed
            || state.current_url.as_ref() != Some(&second)
    });
    if automatic && status == 404 {
        assert_eq!(player.stream(), address_of(&saved[2]));
        player.until("the third film loads", || {
            player.playback().time_pos.is_some()
        });
    } else {
        assert_eq!(player.stream(), second);
        // Its row says which film it is, unless the viewer may not see that (#1793).
        let row = state.borrow().playlist.queue_view(None).rows[1].clone();
        let unavailable = "Jellyfin item unavailable";
        let reason = if status == 404 {
            unavailable
        } else {
            "Jellyfin server unavailable"
        };
        assert_eq!(row.unavailable_reason.as_deref(), Some(reason));
        let title = if status == 404 { unavailable } else { "Second" };
        assert_eq!(row.title, title);
        if status == 404 {
            assert!(player.card().contains("not in your Jellyfin library"));
        } else {
            assert!(
                player
                    .card()
                    .contains("The Jellyfin server is unavailable.")
            );
            // The narrowest panel shows the reason without cutting it short (#1822).
            let item = PlaylistItem::Url(second);
            let line = crate::up_next_view::playlist_row_content(&item, &row, true, true, state);
            let (_, natural, _, _) = line.measure(gtk::Orientation::Horizontal, -1);
            // The list keeps 8 pixels on each side, and so does the row.
            let room = crate::SIDE_PANEL_WIDTH - 32;
            assert!(natural <= room, "{natural} in {room}");
        }
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn automatic_advance_passes_a_missing_saved_film() {
    on_gtk_thread(|| saved_row(404, true));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_chosen_missing_film_and_a_server_outage_stop_the_queue() {
    on_gtk_thread(|| {
        saved_row(404, false);
        saved_row(503, true);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_last_missing_film_says_why_the_queue_ends() {
    on_gtk_thread(|| {
        let films = SavedFilms::back();
        films.goes_on_to(1);
        films.answers(404);
        assert!(advance_playlist_on_eof(&films.player.state));
        films.stops_at(2);

        // Repeat All comes round to the first one, and there it ends as well.
        let films = SavedFilms::back();
        let repeat = okp_core::playlist::RepeatMode::All;
        let state = &films.player.state;
        state.borrow_mut().playlist.set_repeat(repeat);
        films.answers(404);
        assert!(advance_playlist_on_eof(state));
        films.stops_at(0);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn retry_of_a_film_that_is_gone_stays_with_it() {
    on_gtk_thread(|| {
        let films = SavedFilms::back();
        films.goes_on_to(1);
        let (player, state) = (&films.player, &films.player.state);
        if player.playback().paused {
            crate::playback::toggle_play_pause(state);
        }
        // Its place is known once it plays, and Retry opens it there.
        player.until("the place of the film is followed", || {
            films.drain();
            poll_queue_resume(state);
            let state = state.borrow();
            state.queue_resume.place_of(&films.rows[1]).is_some()
        });
        // It breaks off, and the server does not have it any more when the viewer is back.
        let (path, entry) = (player.stream(), state.borrow().current_engine_entry);
        crate::playlist_ops::apply_endfile_error(state, -14, entry, Some(&path), &[]);
        assert!(!player.card().contains("not in your Jellyfin library"));
        films.answers(404);
        crate::playlist_ops::retry_failed_media(state);
        films.stops_at(1);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_the_viewer_takes_out_meanwhile_does_not_come_back() {
    use crate::playlist_ops::{clear_playlist_queue, remove_playlist_item};
    on_gtk_thread(|| {
        for case in ["remove", "clear", "trash", "over"] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.open(FILM);
            player.library.play_home_movie(OTHER.to_owned(), 0.0);
            let state = &player.state;
            let files = ["gone.wav", "kept.wav"].map(|name| {
                let path = folder.path().join(name);
                fs::write(&path, wav(5)).unwrap();
                PlaylistItem::Local(path)
            });
            let queued = queue_playlist_items(state, files.to_vec(), QueueInsertMode::Append);
            assert_eq!(queued, QueueOutcome::Queued(2));
            match case {
                "remove" => assert!(remove_playlist_item(state, 1)),
                "clear" => assert!(clear_playlist_queue(state)),
                "trash" => crate::queue_resume::drop_file(&mut state.borrow_mut(), &files[0]),
                // Nobody took them out: what played is over, and nothing goes on by itself.
                _ => {
                    state.borrow_mut().playlist.set_auto_advance(false);
                    assert!(!advance_playlist_on_eof(state));
                    assert_eq!(player.up_next(), []);
                }
            }
            player.settle();
            let left = match case {
                "clear" => &files[2..],
                "over" => &files[..],
                _ => &files[1..],
            };
            assert_eq!(player.up_next()[1..], *left, "{case}");
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_that_is_in_the_queue_already_follows_the_film_too() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.open(FILM);
        let files = ["first.wav", "second.wav"].map(|name| {
            let path = folder.path().join(name);
            fs::write(&path, wav(5)).unwrap();
            PlaylistItem::Local(path)
        });
        let add = |files: &[PlaylistItem]| {
            queue_playlist_items(&player.state, files.to_vec(), QueueInsertMode::Append)
        };
        assert_eq!(add(&files[..1]), QueueOutcome::Queued(1));
        for (asked, answer) in [
            (&files[..1], QueueOutcome::AlreadyQueued),
            (&files[..], QueueOutcome::Queued(1)),
        ] {
            let film = player.up_next()[0].clone();
            player.library.play_home_movie(OTHER.to_owned(), 0.0);
            assert_eq!(add(asked), answer);
            player.settle();
            assert_ne!(player.up_next()[0], film);
            assert_eq!(player.up_next()[1..], *asked);
        }

        // A playlist page is the same one, however its address was written.
        let page = |url: &str| [PlaylistItem::Url(url.to_owned())];
        let kept = page("https://www.youtube.com/playlist?list=PLokplayer0123456789");
        let written = page("https://m.youtube.com/playlist?list=PLokplayer0123456789&si=share");
        assert_eq!(add(&kept), QueueOutcome::Queued(1));
        let row = player.up_next()[3].clone();
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        assert_eq!(add(&written), QueueOutcome::AlreadyQueued);
        player.settle();
        assert_eq!(player.up_next()[1..], [row]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn one_of_two_equal_rows_can_go() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.open(FILM);
        let state = &player.state;
        let path = folder.path().join("twice.wav");
        fs::write(&path, wav(5)).unwrap();
        let (film, file) = (player.up_next()[0].clone(), PlaylistItem::Local(path));
        let rows = vec![film.clone(), file.clone(), file.clone()];
        let list = Playlist::from_items(rows, Some(&film), false);
        state.borrow_mut().playlist = SessionPlaylist::from(list);
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        queue_playlist_items(state, vec![file.clone()], QueueInsertMode::Append);
        assert!(crate::playlist_ops::remove_playlist_item(state, 1));
        assert_eq!(player.up_next(), [film, file.clone()]);
        player.settle();
        assert_eq!(player.up_next()[1..], [file]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_stays_only_in_the_queue_it_was_added_to_when_that_queue_survives() {
    on_gtk_thread(|| {
        for case in ["park", "refusal", "later choice", "private"] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.play_album();
            player.play_song("first.wav");
            if case == "park" {
                player.library.play_home_movie(FILM.to_owned(), 0.0);
            } else {
                if case == "refusal" {
                    server.host.away.store(true, Ordering::SeqCst);
                }
                player.ask_for_the_album();
            }
            if case == "private" {
                crate::playback::set_private_session(&mut player.state.borrow_mut(), true);
            }
            let path = folder.path().join("added.wav");
            fs::write(&path, wav(5)).unwrap();
            let item = PlaylistItem::Local(path);
            assert_eq!(
                queue_playlist_items(&player.state, vec![item.clone()], QueueInsertMode::Append),
                QueueOutcome::Queued(1)
            );
            let before = player.up_next();
            assert_eq!(before[1..], [item]);
            if case == "private" {
                crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            }
            if case == "later choice" {
                player.ask_for_the_album();
            }
            player.settle();
            if case == "refusal" {
                assert_eq!(player.up_next(), before);
            } else {
                assert_eq!(player.up_next().len(), 1, "{case}");
                assert_ne!(player.up_next()[0], before[0], "{case}");
                if case == "park" {
                    let state = player.state.borrow();
                    assert_eq!(state.lanes.parked().unwrap().queue.list().items(), before);
                }
            }
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_closed_library_loses_its_song_in_both_queues() {
    use super::album_places::{RECORD, RECORDS, refuse, three_libraries};
    on_gtk_thread(|| {
        let server = three_libraries();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.sign_in(&server);
        music.play_remote_album(&player.album(RECORD).unwrap(), 0, false, false);
        player.settle();
        let old = player.stream();
        player.is_on_screen(&old);
        player.play_song("local.wav");

        // The refusal is answered before the tracks of the next album.
        refuse(&server, &[RECORDS]);
        player.library.open_root(RECORDS);
        player.ask_for_the_album();
        player
            .library
            .append_album(vec![PlaylistItem::Url(old.clone())], "A Record Album");
        let local = player.add_local_album("keep.wav");
        assert_eq!(player.up_next().len(), 3);
        player.settle();
        assert!(okp_core::jellyfin::is_withdrawn_song(&old));
        assert_eq!(
            okp_core::jellyfin::queued_music_track(&player.stream()).as_deref(),
            Some(SONG)
        );
        assert_eq!(player.up_next()[1..], [local]);
    });
}

/// #1792: the viewer comes back to a film. The queue that comes round begins it anew.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn previous_goes_on_where_the_film_was_left() {
    on_gtk_thread(|| {
        let films = SavedFilms::back();
        let player = &films.player;
        let place = || {
            films.drain();
            player.playback().time_pos.unwrap_or(-1.0)
        };
        // The place of the film before is seen for a moment longer. Both places are further than a
        // film that begins anew plays while this waits.
        let shows = |index: usize, from: f64, to: f64| {
            assert_eq!(player.stream(), address_of(&films.rows[index]));
            let since = Instant::now();
            player.until("the film is at its place", || {
                let at = place();
                since.elapsed() > Duration::from_secs(1)
                    && (from..to).contains(&at)
                    && player.state.borrow().media_load_state
                        == network_media::MediaLoadState::Playing
            });
        };
        let left = |at: f64| {
            player.poll_at(at - 1.0);
            player.poll_at(at);
        };
        left(70.0);
        assert!(navigate_playlist(&player.state, 1));
        shows(1, 0.0, 20.0);
        left(100.0); // the library hears that the first one was left
        assert!(navigate_playlist(&player.state, -1));
        shows(0, 69.0, 80.0);
        player.poll_at(71.0);
        assert!(crate::playlist_ops::jump_playlist_index(&player.state, 1));
        shows(1, 99.0, 118.0);

        player
            .state
            .borrow_mut()
            .playlist
            .set_repeat(RepeatMode::All);
        assert!(navigate_playlist(&player.state, 1));
        shows(2, 0.0, 20.0);
        player.poll_at(1.0);
        assert!(advance_playlist_on_eof(&player.state));
        shows(0, 0.0, 20.0);
    });
}
