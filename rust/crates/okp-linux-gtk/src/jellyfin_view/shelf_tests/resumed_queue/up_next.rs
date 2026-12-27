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

fn saved_row(status: usize, automatic: bool, repeat: bool) {
    let server = Server::start(vec![
        film(FILM, "First"),
        film(OTHER, "Second"),
        film(EPISODE, "Third"),
    ]);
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
    let state = &player.state;
    state.borrow_mut().playlist = SessionPlaylist::from(list);
    state.borrow_mut().lanes.started(MediaLane::Video, None);
    crate::queue_resume::wait_for_account(state, rows[0].clone(), 50.0);
    player.settle();
    player.until("the first film is back", || player.paused_at(50.0));
    let toast = player.library.status_toast.borrow().clone().unwrap();
    let drain = || {
        crate::track_popovers::drain_mpv_events(state, &toast);
    };
    drain();
    let saved = player.up_next();
    let second = address_of(&saved[1]);
    assert!(okp_core::jellyfin::is_saved_playlist_stream(&second));
    if repeat {
        state
            .borrow_mut()
            .playlist
            .set_repeat(okp_core::playlist::RepeatMode::All);
    }
    server.host.playback_status.store(status, Ordering::SeqCst);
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
    if !repeat {
        server.host.playback_status.store(0, Ordering::SeqCst);
    }
    player.until("the error was handled", || {
        drain();
        let state = state.borrow();
        state.media_load_state == network_media::MediaLoadState::Failed
            || state.current_url.as_ref() != Some(&second)
    });
    if automatic && status == 404 {
        if repeat {
            player.until("repeat ends after the last missing film", || {
                drain();
                let state = state.borrow();
                assert_ne!(
                    state.media_load_state,
                    network_media::MediaLoadState::Failed
                );
                current_history_source(&state).is_none()
            });
        } else {
            assert_eq!(player.stream(), address_of(&saved[2]));
            player.until("the third film loads", || {
                player.playback().time_pos.is_some()
            });
        }
    } else {
        assert_eq!(player.stream(), second);
        if status == 404 {
            assert!(player.card().contains("not in your Jellyfin library"));
        } else {
            assert!(!player.card().contains("not in your Jellyfin library"));
        }
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn automatic_advance_passes_a_missing_saved_film() {
    on_gtk_thread(|| saved_row(404, true, false));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_chosen_missing_film_and_a_server_outage_stop_the_queue() {
    on_gtk_thread(|| {
        saved_row(404, false, false);
        saved_row(503, true, false);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn repeat_stops_when_all_saved_films_are_gone() {
    on_gtk_thread(|| saved_row(404, true, true));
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
