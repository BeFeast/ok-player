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

fn number_of(player: &Player, language: &str) -> i64 {
    let tracks = crate::track_popovers::read_tracks(&player.state);
    let mut tracks = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    let track = tracks.find(|it| it.lang.as_deref() == Some(language));
    track.unwrap().id
}

fn pick(player: &Player, slot: TrackSlot, language: &str) {
    let id = Some(number_of(player, language));
    assert!(crate::file_choices::pick_track(&player.state, slot, id));
}

fn asked(server: &Server) -> usize {
    let lines = server.host.lines.lock().unwrap();
    let files = lines.iter().filter(|line| line.contains("/Subtitles/"));
    files.count()
}

/// The stream broke off.
fn breaks_off(player: &Player) {
    let state = &mut *player.state.borrow_mut();
    let film = state.current_url.clone().unwrap();
    state.media_load_state = network_media::MediaLoadState::Failed;
    state.retry_load_source = Some(network_media::LoadFailureSource::Url(film));
}

/// The stream broke off, and the viewer presses Retry.
fn retry(player: &Player) {
    breaks_off(player);
    crate::playlist_ops::retry_failed_media(&player.state);
    player.settle();
    film_has_loaded(player);
}

/// The private session ends, and the film was loaded again in it. So it comes back at its public place,
/// paused and with another address (#1899), and the viewer presses Play.
fn comes_back_after_private(player: &Player) {
    let before = player.stream();
    assert!(!crate::playback::switch_private_session(&player.state));
    player.library.resume_queue(None);
    player.settle();
    after_polls(player, "the film is back with another address", || {
        let state = player.state.borrow();
        let open = state.current_url.as_deref();
        open.is_some_and(|open| {
            open != before && okp_core::jellyfin::is_saved_playlist_stream(open)
        })
    });
    film_has_loaded(player);
    let paused = || {
        let state = player.state.borrow();
        state.mpv.as_ref().unwrap().observed_playback_state().paused
    };
    assert!(paused(), "it waits for the viewer");
    crate::mpris::set_playback_paused(&player.state, false);
    after_polls(player, "it plays", || !paused());
}

fn song_and_back(player: &Player) {
    player.play_song("song.wav");
    film_has_loaded(player);
    player.return_to_film();
    player.settle();
    film_has_loaded(player);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_added_to_a_jellyfin_film_just_before_a_song_returns_with_the_film() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "One"), film(OTHER, "Two")]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM, OTHER]);
        film_has_loaded(&player);
        let file = folder.path().join("mine.srt");
        fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
        assert!(crate::playlist_ops::load_subtitle_path(
            &player.state,
            file.clone()
        ));
        // No reply is delivered to the window before the song takes over.
        player.play_song("song.wav");
        film_has_loaded(&player);
        assert!(files(&player).is_empty());
        player.return_to_film();
        player.settle();
        film_has_loaded(&player);
        let toast = crate::StatusToast::new();
        after_polls(&player, "the added file is on", || {
            crate::track_popovers::drain_mpv_events(&player.state, &toast);
            crate::track_popovers::read_tracks(&player.state)
                .iter()
                .any(|track| {
                    track.selected
                        && track.external_filename.as_deref().map(Path::new) == Some(file.as_path())
                })
        });
        go_to_next_row(&player);
        film_has_loaded(&player);
        assert!(files(&player).is_empty());
    });
}

/// #1879: the copies that are kept for the next opening of a film.
fn kept_copies(folder: &Path) -> Vec<String> {
    let mut kept = Vec::new();
    let films = fs::read_dir(folder.join("jellyfin-subtitle-files"));
    for film in films.into_iter().flatten().flatten() {
        for file in fs::read_dir(film.path()).into_iter().flatten().flatten() {
            let name = file.file_name().into_string().unwrap();
            // The lock of the film, and what is still being written, have a dot in front.
            if !name.starts_with('.') {
                kept.push(name);
            }
        }
    }
    kept
}

fn wait_for_added_file(player: &Player, file: &Path) {
    let toast = crate::StatusToast::new();
    after_polls(player, "the engine has finished adding the file", || {
        crate::track_popovers::drain_mpv_events(&player.state, &toast);
        // The track can be visible before the reply to selecting it. Handling
        // that reply finishes the import and hands the file to the store.
        player.state.borrow().subtitle_commands.is_empty()
            && files(player).iter().any(|it| Path::new(it) == file)
    });
}

/// #1879: a film that came back with the player plays before its account is known, and the viewer adds a file.
/// It is kept once the account is there, but not over a private session or a cleared history in between.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_that_is_added_before_the_account_is_known_is_kept() {
    for between in ["nothing", "private", "cleared"] {
        on_gtk_thread(move || {
            let server = Server::start(vec![film(FILM, "One")]);
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            // Nobody has signed in yet, as far as the film can tell.
            let account = player.library.hide_account();
            film_has_loaded(&player);
            let file = folder.path().join("mine.srt");
            fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
            assert!(crate::playlist_ops::load_subtitle_path(
                &player.state,
                file.clone()
            ));
            wait_for_added_file(&player, &file);
            assert_eq!(kept_copies(folder.path()), [""; 0]);
            match between {
                "private" => short_private_session(&player),
                "cleared" => player.state.borrow_mut().server_film.forget_late(),
                _ => {}
            }
            player.library.show_account(account);
            if between == "nothing" {
                after_polls(&player, "it is kept", || {
                    kept_copies(folder.path()).len() == 1
                });
            } else {
                let since = Instant::now();
                after_polls(&player, "a while", || {
                    since.elapsed() > Duration::from_secs(1)
                });
                assert_eq!(kept_copies(folder.path()), [""; 0], "{between}");
            }
        });
    }
}

/// #1879: the film loads again and still has the file that was added. The copy of it in the store is no
/// second subtitle beside it, and it is the one to come when the file itself has gone.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_loads_again_has_an_added_file_once() {
    for gone in [false, true] {
        on_gtk_thread(move || {
            let server = Server::start(vec![film(FILM, "One")]);
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            let file = folder.path().join("mine.srt");
            fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
            assert!(crate::playlist_ops::load_subtitle_path(
                &player.state,
                file.clone()
            ));
            let toast = crate::StatusToast::new();
            let kept = || {
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                kept_copies(folder.path()).len() == 1
            };
            after_polls(&player, "it is kept", kept);
            if gone {
                fs::remove_file(&file).unwrap();
            }
            retry(&player);
            let once = || {
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                let files = files(&player);
                files.len() == 1 && (Path::new(&files[0]) == file) != gone
            };
            let what = format!("it is there once, gone: {gone}");
            after_polls(&player, &what, once);
            // The store answers from another thread, maybe after the file itself is there.
            let since = Instant::now();
            after_polls(&player, "the store has answered", || {
                since.elapsed() > Duration::from_secs(2)
            });
            assert!(once(), "{what}, also later");
        });
    }
}

/// #1879: a file that the viewer adds to a film of the library is kept, but none that has to do with a
/// private session: added in one, or before it or in it with the answer of the engine on the other side.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_of_a_private_session_is_never_kept_for_the_film() {
    // Whether the session is private when the file is added, and when the engine answers.
    for (added, answered) in [(false, false), (true, true), (true, false), (false, true)] {
        on_gtk_thread(move || {
            let said = format!("private when added: {added}, when answered: {answered}");
            let server = Server::start(vec![film(FILM, "One")]);
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            // The film is known, and its folder is open.
            let store = folder.path().join("jellyfin-subtitle-files");
            after_polls(&player, "the store is open", || store.is_dir());
            let file = folder.path().join("mine.srt");
            fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
            if added {
                crate::playback::switch_private_session(&player.state);
            }
            assert!(crate::playlist_ops::load_subtitle_path(
                &player.state,
                file.clone()
            ));
            if added != answered {
                crate::playback::switch_private_session(&player.state);
            }
            wait_for_added_file(&player, &file);
            let keeps = !added && !answered;
            if keeps {
                after_polls(&player, "it is kept", || {
                    !kept_copies(folder.path()).is_empty()
                });
            } else {
                // Also not when the film goes on in public.
                if answered {
                    crate::playback::switch_private_session(&player.state);
                }
                let since = Instant::now();
                after_polls(&player, "a while", || {
                    since.elapsed() > Duration::from_secs(1)
                });
                assert_eq!(kept_copies(folder.path()), [""; 0], "{said}");
                let index = fs::read_to_string(folder.path().join("jellyfin-subtitles.json"));
                assert!(!index.unwrap_or_default().contains("kept"), "{said}");
            }
        });
    }
}

/// The same when the film was loaded again in the private session, and comes back anew after it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_of_a_private_session_is_not_kept_when_the_film_comes_back() {
    on_gtk_thread(|| {
        for load_again in [retry, song_and_back] {
            let server = Server::start(vec![film(FILM, "One")]);
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            let store = folder.path().join("jellyfin-subtitle-files");
            after_polls(&player, "the store is open", || store.is_dir());
            assert!(crate::playback::switch_private_session(&player.state));
            let file = folder.path().join("mine.srt");
            fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
            assert!(crate::playlist_ops::load_subtitle_path(
                &player.state,
                file.clone()
            ));
            wait_for_added_file(&player, &file);
            load_again(&player);
            comes_back_after_private(&player);
            let since = Instant::now();
            after_polls(&player, "a while", || {
                since.elapsed() > Duration::from_secs(1)
            });
            assert_eq!(kept_copies(folder.path()), [""; 0]);
            let index = fs::read_to_string(folder.path().join("jellyfin-subtitles.json"));
            assert!(!index.unwrap_or_default().contains("kept"));
        }
    });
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
        // The film marks its own one as the default, and nobody has asked for it (#1770).
        has(&player, None, None, "nothing comes on by itself");
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "the first is on");
        pick(&player, TrackSlot::SecondarySubtitle, "eng");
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
        ("Sign out", |player| player.library.sign_out()),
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
        let first = number_of(&player, "eng");
        pick(&player, TrackSlot::Subtitle, "eng");
        has(&player, Some("eng"), None, "it is the first");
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

/// Nobody picks anything in the film that loads again: its subtitles came on, or stayed off, by
/// themselves.
fn what_came_on_by_itself_stays_in_a_private_session(load_again: fn(&Player)) {
    on_gtk_thread(move || {
        for (chosen, next) in [(Some("rus"), false), (Some("rus"), true), (None, false)] {
            let films = [FILM, OTHER].map(|id| with_files(id, &[HEBREW, RUSSIAN]));
            let server = Server::start(films.to_vec());
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            let languages = Some("he,heb");
            player
                .state
                .borrow_mut()
                .settings
                .set_subtitle_default_language(languages);
            open_on_page(&player, &[FILM, OTHER]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            match chosen {
                Some(language) => pick(&player, TrackSlot::Subtitle, language),
                None => {
                    let slot = TrackSlot::Subtitle;
                    assert!(crate::file_choices::pick_track(&player.state, slot, None));
                }
            }
            has(&player, chosen, None, "it is chosen");
            if next {
                go_to_next_row(&player);
            } else {
                open_on_page(&player, &[FILM, OTHER]);
            }
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            has(&player, chosen, None, "it is so by itself");
            crate::playback::switch_private_session(&player.state);
            let before = asked(&server);
            load_again(&player);
            there(&player, &["heb", "rus"]);
            let what = format!("{chosen:?}, the next episode: {next}");
            has(&player, chosen, None, &what);
            assert_eq!(asked(&server), before, "nothing is asked for in one");
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_came_on_by_itself_stays_in_a_private_session_after_retry() {
    what_came_on_by_itself_stays_in_a_private_session(retry);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_came_on_by_itself_stays_in_a_private_session_after_a_song() {
    what_came_on_by_itself_stays_in_a_private_session(song_and_back);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_that_was_on_its_way_comes_on_after_the_private_session_also_after_retry() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "it is on");
        let slow = &server.host.slow_subtitles;
        slow.lock().unwrap().insert("1".to_owned());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb"]);
        crate::playback::switch_private_session(&player.state);
        slow.lock().unwrap().clear();
        retry(&player);
        there(&player, &["heb"]);
        has(&player, None, None, "Russian is not there");
        comes_back_after_private(&player);
        there(&player, &["heb", "rus"]);
        has(&player, Some("rus"), None, "it is remembered");
    });
}

/// The server has another file under a number by the time that the film loads again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_that_the_server_counts_anew_is_not_taken_for_another() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        crate::playback::switch_private_session(&player.state);
        player.play_song("song.wav");
        film_has_loaded(&player);
        server.change(FILM, |film| {
            let files = [(0, "eng"), RUSSIAN, (2, "heb")];
            film["MediaStreams"] = with_files(FILM, &files)["MediaStreams"].clone();
        });
        player.return_to_film();
        player.settle();
        film_has_loaded(&player);
        after_polls(&player, "only the same one is left", || {
            subtitles_of(&player).0 == ["rus"]
        });
        server.host.damaged_subtitles.lock().unwrap().clear();
        comes_back_after_private(&player);
        there(&player, &["rus", "eng", "heb"]);
        assert_eq!(subtitles_of(&player).0.len(), 3);
    });
}

/// The server has ended the sign-in. The parked film can come back once the account is back.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_parked_film_keeps_its_files_when_the_sign_in_expires_but_not_after_sign_out() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        let files = files(&player);
        player.play_song("song.wav");
        film_has_loaded(&player);
        server.host.expired.store(true, Ordering::SeqCst);
        player.return_to_film();
        player.settle();
        assert!(!player.library.is_signed_in());
        player.poll();
        assert_eq!(on_disk(&files), 2, "it is still the same viewing");
        server.host.expired.store(false, Ordering::SeqCst);
        player.sign_in(&server);
        player.poll();
        assert_eq!(on_disk(&files), 2, "the same account is back");
        player.library.sign_out();
        assert_eq!(on_disk(&files), 0);
    });
}

/// The server goes away while the viewer seeks. Retry goes on where the film was played, with the
/// subtitles that it had, and so does the way back from a `song` that starts while the seek still waits
/// (#1825). With a real engine and the polls of the window.
fn breaks_off_and_goes_on(
    (player, server): (&Player, &Server),
    second: Option<&str>,
    private: bool,
    song: bool,
    what: &str,
) {
    use network_media::MediaLoadState::{Failed, Playing};
    let toast = crate::StatusToast::new();
    let look = || polls_of_the_window(player, &toast);
    let load = || player.state.borrow().media_load_state;
    if private {
        crate::playback::switch_private_session(&player.state);
    }
    assert!(crate::playback::seek_absolute(&player.state, 40.0));
    player.until("further on", || {
        look();
        place(player).is_some_and(|at| (40.3..60.0).contains(&at))
    });
    let (stream, before) = (player.stream(), asked(server));
    // It says nothing for a while before it refuses, and the window looks on meanwhile.
    let gone = &server.host.hangs;
    gone.store(true, Ordering::SeqCst);
    assert!(crate::playback::seek_absolute(&player.state, 1500.0));
    player.until("the seek waits", || {
        look();
        place(player).is_some_and(|at| at > 1000.0)
    });
    look();
    let played = if song {
        player.waits_in_vain(look);
        crate::music_lane::sync_loaded(&player.state, true); // as the window does
        player.play_song("over.wav");
        let parked = crate::music_lane::parked_summary(&player.state.borrow());
        parked.expect("the film waits under the song").2
    } else {
        player.until("the card", || {
            look();
            load() == Failed
        });
        let state = player.state.borrow();
        let card = state.last_load_diagnostic.as_ref().unwrap();
        assert_eq!(card.message, okp_session::repeat_round::BROKE_OFF, "{what}");
        state.mpv.as_ref().unwrap().last_place().unwrap()
    };
    assert!((40.0..70.0).contains(&played), "{what}: {played}");
    gone.store(false, Ordering::SeqCst);
    // The clock hardly moves from here on: however late the window looks, it sees where the film began.
    let slowly = [("speed".to_owned(), "0.01".to_owned())];
    let engine = |set: &dyn Fn(&Mpv)| set(player.state.borrow().mpv.as_ref().unwrap());
    engine(&|mpv| mpv.apply_options(&slowly).unwrap());
    if song {
        player.return_to_film();
        player.settle();
    } else {
        crate::playlist_ops::retry_failed_media(&player.state);
    }
    player.until("it goes on", || {
        look();
        player.state.borrow().current_url.as_deref() == Some(stream.as_str())
            && load() == Playing
            && place(player).is_some_and(|at| at > played - 1.5)
    });
    engine(&|mpv| assert!(mpv.observed_speed() < 0.02, "{what}: too fast"));
    let at = place(player).unwrap();
    assert!((at - played).abs() < 3.0, "{what}: {at}, not {played}");
    has(player, Some("rus"), second, what);
    if private {
        assert_eq!(asked(server), before, "nothing is asked for in one");
    }
}

fn polls_of_the_window(player: &Player, toast: &crate::StatusToast) {
    crate::track_popovers::drain_mpv_events(&player.state, toast);
    crate::playlist_ops::refresh_history(&player.state);
    crate::playlist_ops::poll_playlist(&player.state);
    crate::playlist_ops::sync_round(&player.state, Instant::now());
    crate::queue_resume::poll_queue_resume(&player.state);
}

fn place(player: &Player) -> Option<f64> {
    let state = player.state.borrow();
    let mpv = state.mpv.as_ref().unwrap();
    mpv.observed_playback_state().time_pos
}

/// The engine holds less than what is left of the film.
fn with_a_small_cache(player: Player) -> Player {
    let small = [
        ("demuxer-max-bytes".to_owned(), "65536".to_owned()),
        ("demuxer-max-back-bytes".to_owned(), "0".to_owned()),
    ];
    let state = player.state.borrow();
    state.mpv.as_ref().unwrap().apply_options(&small).unwrap();
    drop(state);
    player
}

const WAYS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

/// #1753 and #1762 together, in a film that was opened now.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_that_breaks_off_during_a_seek_goes_on_there_with_its_subtitles() {
    on_gtk_thread(|| {
        let media = matroska(1800, "eng");
        for (by_itself, (private, song)) in [false, true]
            .into_iter()
            .flat_map(|by_itself| WAYS.map(|way| (by_itself, way)))
        {
            let what = format!("private {private}, on by itself {by_itself}, song {song}");
            let films = [FILM, OTHER].map(|id| with_files(id, &[HEBREW, RUSSIAN]));
            let server = Server::start_with(films.to_vec(), media.clone());
            let folder = tempfile::tempdir().unwrap();
            let player = with_a_small_cache(start_player(&server, folder.path()));
            open_on_page(&player, &[FILM, OTHER]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            pick(&player, TrackSlot::Subtitle, "rus");
            has(&player, Some("rus"), None, "the first is on");
            let second = (!by_itself).then_some("heb");
            if by_itself {
                open_on_page(&player, &[FILM, OTHER]);
                film_has_loaded(&player);
                there(&player, &["heb", "rus"]);
            } else {
                pick(&player, TrackSlot::SecondarySubtitle, "heb");
            }
            has(&player, Some("rus"), second, "before the break");
            breaks_off_and_goes_on((&player, &server), second, private, song, &what);
        }
    });
}

/// The same with the film of the last start, whose place the queue keeps too, and Retry asks the queue
/// first.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_of_the_last_start_that_breaks_off_goes_on_there_with_its_subtitles() {
    use okp_core::jellyfin::{SubtitleChoices, SubtitleMemory};
    let start = |folder: &Path| {
        let player = Player::plain_start(folder);
        let choices = SubtitleChoices::at(folder.join("jellyfin-subtitles.json"));
        player.state.borrow_mut().server_film.memory = SubtitleMemory::new(choices);
        with_a_small_cache(player)
    };
    on_gtk_thread(move || {
        let media = matroska(1800, "eng");
        for (private, song) in WAYS {
            let what = format!("of the last start, private {private}, song {song}");
            let films = vec![with_files(FILM, &[HEBREW, RUSSIAN])];
            let server = Server::start_with(films, media.clone());
            let folder = tempfile::tempdir().unwrap();
            let player = start(folder.path());
            player.sign_in(&server);
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            pick(&player, TrackSlot::Subtitle, "rus");
            has(&player, Some("rus"), None, "it is on");
            assert!(crate::playback::seek_absolute(&player.state, 30.0));
            let toast = crate::StatusToast::new();
            player.until("further on", || {
                polls_of_the_window(&player, &toast);
                place(&player).is_some_and(|at| (30.2..60.0).contains(&at))
            });
            assert!(crate::playback::play_or_pause(&player.state));
            player.until("it is paused", || {
                polls_of_the_window(&player, &toast);
                let state = player.state.borrow();
                let mpv = state.mpv.as_ref().unwrap();
                mpv.observed_playback_state().paused
            });
            let left = place(&player).unwrap();
            player.close();

            let player = start(folder.path());
            player.shows_the_film();
            player.sign_in(&server);
            player.until("it is back at its place", || {
                polls_of_the_window(&player, &toast);
                let loaded = network_media::MediaLoadState::Playing;
                player.state.borrow().media_load_state == loaded && player.paused_at(left)
            });
            there(&player, &["heb", "rus"]);
            has(&player, Some("rus"), None, "it is remembered");
            assert!(crate::playback::play_or_pause(&player.state));
            breaks_off_and_goes_on((&player, &server), None, private, song, &what);
        }
    });
}

/// The film loads again in a private session. The file that could not be read before it is asked for
/// after it, and no other one.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_file_that_could_not_be_read_comes_after_a_private_session_with_a_retry() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "it is on");
        let damaged = &server.host.damaged_subtitles;
        damaged.lock().unwrap().insert("1".to_owned());
        retry(&player);
        after_polls(&player, "it could not be read", || {
            let state = player.state.borrow();
            state.server_subtitles.failed() == [1] && !state.server_subtitles.is_busy()
        });
        damaged.lock().unwrap().clear();
        crate::playback::switch_private_session(&player.state);
        retry(&player);
        there(&player, &["heb"]);
        let private = files(&player);
        assert!(!private.is_empty());
        let before = asked(&server);
        comes_back_after_private(&player);
        has(&player, Some("rus"), None, "it is back");
        // None of the copies of the private session is used or left.
        assert_eq!(on_disk(&private), 0);
        assert!(files(&player).iter().all(|file| !private.contains(file)));
        let lines = server.host.lines.lock().unwrap();
        let files = lines.iter().filter(|line| line.contains("/Subtitles/"));
        let later: Vec<_> = files.skip(before).collect();
        // The film was closed with the private session, and its copies went with it. It opens anew, so it
        // asks for its files as it does from its page: for each of them once.
        let times = |file: &str| later.iter().filter(|it| it.contains(file)).count();
        assert_eq!(times("/Subtitles/1/"), 1, "{later:?}");
        assert!(times("/Subtitles/0/") <= 1, "{later:?}");
    });
}

/// #1829: a new player on the same disk, and then the next episode.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn both_subtitles_come_back_after_a_new_start_and_go_on_to_the_next_episode() {
    on_gtk_thread(|| {
        // A file of the server, a track inside the film, and Off after one was on.
        for second in [Some("heb"), Some("eng"), None] {
            let films = [FILM, OTHER].map(|id| with_files(id, &[HEBREW, RUSSIAN]));
            let server = Server::start_with(films.to_vec(), matroska(LENGTH as u32, "eng"));
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            pick(&player, TrackSlot::Subtitle, "rus");
            has(&player, Some("rus"), None, "the first is on");
            pick(
                &player,
                TrackSlot::SecondarySubtitle,
                second.unwrap_or("heb"),
            );
            has(&player, Some("rus"), second.or(Some("heb")), "both are on");
            if second.is_none() {
                let slot = TrackSlot::SecondarySubtitle;
                assert!(crate::file_choices::pick_track(&player.state, slot, None));
                has(&player, Some("rus"), None, "it is off");
            }
            crate::file_choices::settle_server_film(&mut player.state.borrow_mut());
            player.state.borrow_mut().mpv.take();
            drop(player);

            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM, OTHER]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            has(&player, Some("rus"), second, "after a new start");
            go_to_next_row(&player);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            has(&player, Some("rus"), second, "in the next episode");
        }
    });
}

/// The player closes at once, before a poll has shown the second subtitle.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_second_subtitle_chosen_right_before_the_player_closes_is_kept() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        for (language, index) in [("rus", 1), ("heb", 0), ("rus", 1), ("heb", 0)] {
            pick(&player, TrackSlot::SecondarySubtitle, language);
            crate::file_choices::settle_server_film(&mut player.state.borrow_mut());
            let kept = fs::read(folder.path().join("jellyfin-subtitles.json")).unwrap();
            let kept: Value = serde_json::from_slice(&kept).unwrap();
            let film = kept.as_object().unwrap().values().next().unwrap();
            let expected = json!({"sidecar":{"index":index,"language":language}});
            assert_eq!(film["second"], expected);
        }
    });
}

/// Two subtitles inside the episodes, which both have the same tracks. Nothing is written down.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn both_subtitles_go_on_to_the_next_episode_in_a_private_session() {
    on_gtk_thread(|| {
        let films = [FILM, OTHER].map(|id| with_files(id, &[]));
        let server = Server::start_with(films.to_vec(), matroska(LENGTH as u32, "eng"));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM, OTHER]);
        film_has_loaded(&player);
        crate::playback::switch_private_session(&player.state);
        // The engine turns one on by itself, and only for a moment: it is not asked which.
        let inside = || {
            let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
            let tracks = tracks.filter(|it| it.kind == TrackKind::Subtitle);
            tracks.map(|it| it.id).collect::<Vec<_>>()
        };
        player.until("both tracks are there", || inside().len() == 2);
        let (first, second) = (Some(inside()[0]), Some(inside()[1]));
        let on = |what: &str| {
            after_polls(&player, what, || {
                subtitle_on(&player) == first && second_on(&player) == second
            });
        };
        assert!(crate::file_choices::pick_track(
            &player.state,
            TrackSlot::Subtitle,
            first
        ));
        let slot = TrackSlot::SecondarySubtitle;
        assert!(crate::file_choices::pick_track(&player.state, slot, second));
        on("both are on");
        go_to_next_row(&player);
        film_has_loaded(&player);
        on("in the next episode");
        retry(&player);
        on("after Retry there");
        assert!(!folder.path().join("jellyfin-subtitles.json").exists());
    });
}

/// The card is on the screen, and the pages of Settings still offer the subtitles.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn subtitles_that_are_chosen_on_the_card_are_there_after_retry() {
    on_gtk_thread(|| {
        let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        pick(&player, TrackSlot::Subtitle, "rus");
        pick(&player, TrackSlot::SecondarySubtitle, "heb");
        has(&player, Some("rus"), Some("heb"), "both are on");
        breaks_off(&player);
        let slot = TrackSlot::SecondarySubtitle;
        assert!(crate::file_choices::pick_track(&player.state, slot, None));
        pick(&player, TrackSlot::Subtitle, "heb");
        retry(&player);
        there(&player, &["heb", "rus"]);
        has(&player, Some("heb"), None, "as it was chosen on the card");
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        there(&player, &["heb", "rus"]);
        has(&player, Some("heb"), None, "and it is remembered");
    });
}

/// The second subtitle on the screen, by its number in the engine.
fn second_on(player: &Player) -> Option<i64> {
    crate::track_popovers::read_secondary_subtitle_id(&player.state)
}

/// Nothing but its number tells the track: both are without a language. A new player gives it to the
/// film, and the next episode has it too.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_very_same_second_subtitle_goes_on_after_a_new_start() {
    on_gtk_thread(|| {
        let films = [FILM, OTHER, EPISODE].map(|id| with_files(id, &[]));
        let server = Server::start_with(films.to_vec(), matroska(LENGTH as u32, "und"));
        let folder = tempfile::tempdir().unwrap();
        let open = || {
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM, OTHER, EPISODE]);
            film_has_loaded(&player);
            player
        };
        let player = open();
        let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
        let tracks = tracks.filter(|it| it.kind == TrackKind::Subtitle);
        let tracks: Vec<_> = tracks.map(|it| it.id).collect();
        let (first, second) = (Some(tracks[0]), Some(tracks[1]));
        for (slot, id) in [
            (TrackSlot::Subtitle, first),
            (TrackSlot::SecondarySubtitle, second),
        ] {
            assert!(crate::file_choices::pick_track(&player.state, slot, id));
        }
        after_polls(&player, "it is on", || second_on(&player) == second);
        player.state.borrow_mut().mpv.take();
        drop(player);

        let player = open();
        after_polls(&player, "after a new start", || {
            second_on(&player) == second
        });
        for what in ["in the next episode", "and in the one behind it"] {
            go_to_next_row(&player);
            film_has_loaded(&player);
            after_polls(&player, what, || second_on(&player) == second);
        }
    });
}

/// Settings name English, so the track inside is the first subtitle of the second episode, and the second
/// one waits for it. The viewer presses Off there, and the third episode has the same tracks.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_text_that_was_turned_off_is_not_the_second_one_of_the_next_episode() {
    on_gtk_thread(|| {
        let films = vec![
            with_files(FILM, &[RUSSIAN]),
            with_files(OTHER, &[]),
            with_files(EPISODE, &[]),
        ];
        let server = Server::start_with(films, matroska(LENGTH as u32, "eng"));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let languages = Some("en,eng");
        player
            .state
            .borrow_mut()
            .settings
            .set_subtitle_default_language(languages);
        open_on_page(&player, &[FILM, OTHER, EPISODE]);
        film_has_loaded(&player);
        there(&player, &["rus"]);
        let inside = subtitle_on(&player);
        assert!(inside.is_some());
        pick(&player, TrackSlot::Subtitle, "rus");
        has(&player, Some("rus"), None, "the first is on");
        let slot = TrackSlot::SecondarySubtitle;
        assert!(crate::file_choices::pick_track(&player.state, slot, inside));
        after_polls(&player, "both are on", || second_on(&player) == inside);
        go_to_next_row(&player);
        film_has_loaded(&player);
        after_polls(&player, "it is the first one there", || {
            subtitle_on(&player) == inside && second_on(&player).is_none()
        });
        assert!(crate::file_choices::pick_track(
            &player.state,
            TrackSlot::Subtitle,
            None
        ));
        has(&player, None, None, "nothing is on");
        go_to_next_row(&player);
        film_has_loaded(&player);
        has(&player, None, None, "nor in the next episode");
    });
}

/// The files of a server follow the last choice too: none after Off, and its language goes before that
/// of the settings.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_files_of_a_server_follow_the_last_choice_before_the_settings() {
    on_gtk_thread(|| {
        for (last, expected) in [("", Some("rus")), ("he", Some("heb")), ("off", None)] {
            let server = Server::start(vec![with_files(FILM, &[HEBREW, RUSSIAN])]);
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            {
                let settings = &mut player.state.borrow_mut().settings;
                settings.set_subtitle_default_language(Some("ru,rus"));
                settings.set_last_subtitle_choice(last);
            }
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            there(&player, &["heb", "rus"]);
            has(&player, expected, None, &format!("last: {last:?}"));
        }
    });
}

/// A film that was open before is loaded with the subtitle it had, so neither the last choice nor
/// Settings have a say in that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_opens_again_is_loaded_with_its_subtitle_and_the_rule_keeps_out_of_it() {
    on_gtk_thread(|| {
        let server =
            Server::start_with(vec![with_files(FILM, &[])], matroska(LENGTH as u32, "eng"));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        {
            let settings = &mut player.state.borrow_mut().settings;
            settings.set_subtitle_default_language(Some("en,eng"));
        }
        let follows_rule = || player.state.borrow().choices.follows_the_rule();
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        after_polls(&player, "the full text", || subtitle_on(&player) == Some(2));
        assert!(follows_rule());
        let (state, slot) = (&player.state, TrackSlot::Subtitle);
        assert!(crate::file_choices::pick_track(state, slot, Some(1)));
        after_polls(&player, "it is picked", || subtitle_on(&player) == Some(1));
        // It opens anew, by itself, and the engine loads it with what it had.
        let stream = player.stream();
        let film = PlaylistItem::Url(stream.clone());
        let state = &mut *state.borrow_mut();
        let explicit = okp_core::history::HistoryOpenIntent::Explicit;
        for (asked, by_the_rule) in [(false, true), (true, false)] {
            if asked {
                state.choices.loads(&stream);
            }
            crate::file_choices::opens(state, &film, explicit, false);
            crate::file_choices::loaded(state, film.clone(), None);
            assert_eq!(state.choices.follows_the_rule(), by_the_rule, "{asked}");
        }
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn an_imported_jellyfin_subtitle_returns_after_reopening_and_goes_on_sign_out() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "One"), film(OTHER, "Two")]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        let source = folder.path().join("local.eng.srt");
        fs::write(&source, "1\n00:00:00,000 --> 00:00:50,000\nKept\n\n").unwrap();
        assert!(crate::playlist_ops::load_subtitle_path(
            &player.state,
            source.clone()
        ));

        let toast = crate::StatusToast::new();
        after_polls(&player, "the accepted import has a stored copy", || {
            crate::track_popovers::drain_mpv_events(&player.state, &toast);
            let index = folder.path().join("jellyfin-subtitles.json");
            fs::read(index)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|index| {
                    Some(index.as_object()?.values().any(|entry| {
                        entry["files"][0]["id"].is_string()
                            && entry["pick"]["kept"]["id"].is_string()
                    }))
                })
                == Some(true)
        });
        fs::remove_file(source).unwrap();

        open_on_page(&player, &[OTHER]);
        film_has_loaded(&player);
        assert!(files(&player).is_empty());
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        let stored = || {
            crate::track_popovers::read_tracks(&player.state)
                .into_iter()
                .find(|track| track.kind == TrackKind::Subtitle && track.selected)
                .and_then(|track| track.external_filename)
                .map(PathBuf::from)
                .filter(|path| path.starts_with(folder.path().join("jellyfin-subtitle-files")))
        };
        after_polls(&player, "the stored file is selected again", || {
            crate::track_popovers::drain_mpv_events(&player.state, &toast);
            stored().is_some()
        });
        let path = stored().unwrap();
        assert!(path.is_file());
        player.library.sign_out();
        assert!(!path.exists());
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_slow_subtitle_and_a_held_index_do_not_stall_the_window() {
    use std::os::unix::fs::OpenOptionsExt;

    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "One")]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.path().join("jellyfin-subtitles.json.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        let before = Instant::now();
        crate::playlist_ops::refresh_history(&player.state);
        assert!(
            before.elapsed() < Duration::from_millis(90),
            "the window waited for the subtitle index"
        );
        drop(lock);

        let fifo = folder.path().join("waiting.srt");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(crate::playlist_ops::load_subtitle_path(
            &player.state,
            fifo.clone()
        ));
        let mut writer = None;
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while writer.is_none() {
            writer = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
                .ok();
            assert!(
                Instant::now() < deadline,
                "subtitle reader did not open the pipe"
            );
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }

        let responsive = Rc::new(std::cell::Cell::new(false));
        let still_responsive = responsive.clone();
        glib::idle_add_local_once(move || still_responsive.set(true));
        player.until(
            "window dispatches an idle callback before the pipe closes",
            || {
                crate::playlist_ops::refresh_history(&player.state);
                responsive.get()
            },
        );
        assert!(files(&player).is_empty());
        use std::io::Write;
        writer
            .unwrap()
            .write_all(b"1\n00:00:00,000 --> 00:00:50,000\nDelayed\n\n")
            .unwrap();
        let toast = crate::StatusToast::new();
        after_polls(
            &player,
            "the file arrives after the window responded",
            || {
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                !files(&player).is_empty()
            },
        );
    });
}
