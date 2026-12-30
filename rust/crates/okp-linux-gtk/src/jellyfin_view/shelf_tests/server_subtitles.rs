//! #1753: the subtitles of a film come back when it loads again, also the second one and in a
//! private session, and a short private session costs none of those that are on their way.

use super::*;
use okp_core::hand_picked_tracks::TrackSlot;

const HEBREW: (i32, &str) = (0, "heb");
const RUSSIAN: (i32, &str) = (1, "rus");

fn with_files(id: &str, files: &[(i32, &str)]) -> Value {
    let mut film = film(id, id);
    let streams = files.iter().map(|(index, language)| {
        json!({"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
            "Codec":"subrip","Index":index,"Language":language})
    });
    film["MediaStreams"] = streams.collect();
    film
}

/// The languages of the first subtitle and of the second one.
fn on(player: &Player) -> (Option<String>, Option<String>) {
    let second = crate::track_popovers::read_secondary_subtitle_id(&player.state);
    let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
    let mut on = (None, None);
    for track in tracks.filter(|it| it.kind == TrackKind::Subtitle && it.selected) {
        let slot = if Some(track.id) == second {
            &mut on.1
        } else {
            &mut on.0
        };
        *slot = track.lang;
    }
    on
}

fn has(player: &Player, first: Option<&str>, second: Option<&str>, what: &str) {
    let expected = (first.map(str::to_owned), second.map(str::to_owned));
    after_polls(player, what, || on(player) == expected);
}

fn there(player: &Player, languages: &[&str]) {
    let all = || subtitles_of(player).0;
    after_polls(player, "the files are there", || {
        languages.iter().all(|it| all().iter().any(|had| had == it))
    });
}

fn pick(player: &Player, slot: TrackSlot, language: &str) {
    let tracks = crate::track_popovers::read_tracks(&player.state);
    let mut tracks = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    let track = tracks.find(|it| it.lang.as_deref() == Some(language));
    let id = Some(track.unwrap().id);
    assert!(crate::file_choices::pick_track(&player.state, slot, id));
}

fn asked(server: &Server) -> usize {
    let lines = server.host.lines.lock().unwrap();
    let files = lines.iter().filter(|line| line.contains("/Subtitles/"));
    files.count()
}

/// The stream broke off, and the viewer presses Retry.
fn retry(player: &Player) {
    {
        let state = &mut *player.state.borrow_mut();
        let film = state.current_url.clone().unwrap();
        state.media_load_state = network_media::MediaLoadState::Failed;
        state.retry_load_source = Some(network_media::LoadFailureSource::Url(film));
    }
    crate::playlist_ops::retry_failed_media(&player.state);
    player.settle();
    film_has_loaded(player);
}

fn song_and_back(player: &Player) {
    player.play_song("song.wav");
    film_has_loaded(player);
    player.return_to_film();
    player.settle();
    film_has_loaded(player);
}

fn a_second_subtitle_inside_the_film_comes_back(load_again: fn(&Player)) {
    on_gtk_thread(move || {
        let films = vec![with_files(FILM, &[HEBREW, RUSSIAN])];
        let server = Server::start_with(films, matroska(LENGTH as u32, "eng"));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        let by_itself = subtitle_on(&player).expect("the engine turns one on by itself");
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "the first is on");
        let slot = TrackSlot::SecondarySubtitle;
        assert!(crate::file_choices::pick_track(
            &player.state,
            slot,
            Some(by_itself)
        ));
        has(&player, Some("rus"), Some("eng"), "both are on");
        load_again(&player);
        there(&player, &["heb", "rus"]);
        has(&player, Some("rus"), Some("eng"), "both are on again");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_subtitle_inside_the_film_comes_back_after_retry() {
    a_second_subtitle_inside_the_film_comes_back(retry);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_subtitle_inside_the_film_comes_back_after_a_song() {
    a_second_subtitle_inside_the_film_comes_back(song_and_back);
}

fn the_files_stay_in_a_private_session(load_again: fn(&Player)) {
    on_gtk_thread(move || {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "it is on");
        crate::playback::switch_private_session(&player.state);
        let before = asked(&server);
        load_again(&player);
        has(&player, Some("rus"), None, "it is on again");
        assert_eq!(asked(&server), before, "nothing is asked for in one");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_files_stay_in_a_private_session_after_retry() {
    the_files_stay_in_a_private_session(retry);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_files_stay_in_a_private_session_after_a_song() {
    the_files_stay_in_a_private_session(song_and_back);
}

/// On for a moment, and off again.
fn short_private_session(player: &Player) {
    for _ in 0..2 {
        crate::playback::switch_private_session(&player.state);
        for _ in 0..3 {
            crate::playlist_ops::refresh_history(&player.state);
        }
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_language_of_the_episode_before_outlives_a_short_private_session() {
    on_gtk_thread(|| {
        let films = [FILM, OTHER].map(|id| with_files(id, &[HEBREW, RUSSIAN]));
        let server = Server::start(films.to_vec());
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM, OTHER]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "it is on");
        let slow = &server.host.slow_subtitles;
        slow.lock().unwrap().insert("1".to_owned());
        go_to_next_row(&player);
        film_has_loaded(&player);
        there(&player, &["heb"]);
        has(&player, None, None, "Russian is still to come");
        short_private_session(&player);
        slow.lock().unwrap().clear();
        there(&player, &["heb", "rus"]);
        has(&player, Some("rus"), None, "it goes on");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_remembered_file_that_is_read_the_second_time_is_on() {
    on_gtk_thread(|| {
        let files = [HEBREW, RUSSIAN, (3, "eng")];
        let server = Server::start(vec![with_files(FILM, &files)]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus", "eng"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "it is on");
        let host = &server.host;
        let (slow, damaged) = (&host.slow_subtitles, &host.damaged_subtitles);
        slow.lock().unwrap().insert("3".to_owned());
        damaged.lock().unwrap().insert("1".to_owned());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        after_polls(&player, "it could not be read", || {
            player.state.borrow().server_subtitles.failed() == [1]
        });
        damaged.lock().unwrap().clear();
        short_private_session(&player);
        slow.lock().unwrap().clear();
        there(&player, &["heb", "rus", "eng"]);
        has(&player, Some("rus"), None, "it is remembered");
    });
}

/// Where the files of the server are on this disk. The engine has all of them.
fn files(player: &Player) -> Vec<String> {
    let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
    tracks.filter_map(|track| track.external_filename).collect()
}

fn on_disk(files: &[String]) -> usize {
    files.iter().filter(|file| Path::new(file).exists()).count()
}

/// Its files wait with a film that a song has parked, and go as soon as it cannot come back.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_files_of_a_parked_film_go_with_it() {
    type Ends = fn(&Player);
    let ways: [(&str, Ends); 5] = [
        ("Sign out", |player| player.library.leave_account(false)),
        ("adult content is hidden", |player| {
            player.library.set_show_adult(false);
        }),
        ("another film", |player| {
            player.open(OTHER);
        }),
        ("the queue ends", |player| {
            let mut state = player.state.borrow_mut();
            crate::music_lane::drop_parked_rows(&mut state, |_| true);
        }),
        ("the window closes", |player| {
            let app = crate::tests::test_application();
            let window = gtk::ApplicationWindow::builder().application(&app).build();
            window.present();
            let state = Rc::clone(&player.state);
            crate::keyboard::connect_progress_persistence(&app, &window, state, Rc::default());
            window.close();
        }),
    ];
    on_gtk_thread(move || {
        for (parked, (what, ends)) in ways.into_iter().flat_map(|way| [(true, way), (false, way)]) {
            let films = [FILM, OTHER].map(|id| with_files(id, &[HEBREW, RUSSIAN]));
            let server = Server::start(films.to_vec());
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            player.library.set_show_adult(true);
            player.settle();
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            let files = files(&player);
            assert_eq!(on_disk(&files), 2);
            for file in &files {
                assert!(!file.contains("Film") && !file.contains(FILM), "{file}");
            }
            if parked {
                player.play_song("song.wav");
                film_has_loaded(&player);
                crate::playlist_ops::refresh_history(&player.state);
                assert_eq!(on_disk(&files), 2, "they wait with the film");
            } else if what == "the queue ends" {
                continue; // that is about what is parked
            }
            ends(&player);
            assert_eq!(on_disk(&files), 0, "{what}, parked: {parked}");
            crate::tests::settle_main_loop(20);
        }
    });
}

/// libmpv does not turn a track on in both places. The second one is asked for again when it is free.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_engine_does_not_have_one_track_as_both_subtitles() {
    on_gtk_thread(|| {
        let films = vec![with_files(FILM, &[HEBREW])];
        let server = Server::start_with(films, matroska(LENGTH as u32, "eng"));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb"]);
        let first = subtitle_on(&player).unwrap();
        let ask = || {
            let state = player.state.borrow();
            let mpv = state.mpv.as_ref().unwrap();
            mpv.select_secondary_subtitle(Some(first)).is_ok()
        };
        let answer = ask();
        eprintln!("ENGINE: asked for the first track as the second: ok {answer}");
        has(&player, Some("eng"), None, "it stays the first");
        pick(&player, TrackSlot::Subtitle, "heb");
        has(
            &player,
            Some("heb"),
            None,
            "the engine does not remember it",
        );
        assert!(ask());
        has(&player, Some("heb"), Some("eng"), "it is free now");
    });
}
