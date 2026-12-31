//! #1827: ways in which films of Play Next, their order or what the viewer chose for them could get
//! lost, and ways in which one could be seen by somebody who must not see it.
use super::*;
use crate::playlist::LibraryChange;
use crate::playlist::tests::LABELLED;

fn act(session: &Session, action: PlaylistAction) -> DispatchResult {
    session.dispatch(&Command::Playlist { action })
}

fn waits(session: &Session) -> bool {
    playlist(session).waiting_at.is_some()
}

fn play(session: &Session, engine: &FakeState) {
    let result = session.dispatch(&Command::TogglePause {});
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    report_loaded(session, engine);
}

fn history(session: &Session, action: HistoryAction) {
    session.dispatch(&Command::History { action });
}

/// The viewer goes past a film, by a click below it or by Previous. It has not played and goes on waiting.
#[test]
fn a_film_that_the_viewer_went_past_goes_on_waiting() {
    let player = Player::new();
    for (closed, step) in [
        (false, PlaylistAction::Jump { index: 2 }),
        (false, PlaylistAction::Previous {}),
        (true, PlaylistAction::Jump { index: 1 }),
    ] {
        for opens_another in [false, true] {
            let (session, engine) = player.starts(true);
            if !closed {
                player.opens_a_file(&session, &engine);
            }
            player.adds(&session, SECOND);
            player.adds(&session, FILM);
            let result = act(&session, step.clone());
            assert!(matches!(result, DispatchResult::Accepted { .. }));
            report_loaded(&session, &engine);
            if opens_another {
                player.opens_a_file(&session, &engine);
                assert_eq!(titles(&session)[1..], ["Film"], "{step:?} {closed}");
            } else {
                session.dispatch(&Command::Close {});
                assert_eq!(titles(&session), ["Film"], "{step:?} {closed}");
                assert!(waits(&session));
            }
        }
    }
}

/// A hidden film is passed over, and the viewer allows it while the next one plays.
#[test]
fn a_film_that_is_allowed_again_while_the_next_one_plays_goes_on_waiting() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    player.library.lock().unwrap().hides(FILM);
    assert!(wait_for(|| !titles(&session).contains(&"Film".to_owned())));
    play(&session, &engine);
    player.library.lock().unwrap().hides("");
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Film"]);
}

/// The history is cleared, and then films are added with nothing open. They are a new queue.
#[test]
fn films_added_after_the_history_was_cleared_are_kept_over_a_quit() {
    for plays in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        history(&session, HistoryAction::Clear {});
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        if plays {
            play(&session, &engine);
        }
        quits(session);
        let (session, _) = player.starts(true);
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "plays: {plays}"
        );
        assert_eq!(waits(&session), !plays);
    }
}

/// The file that plays goes to the Trash. The films behind it wait for Play, and a quit keeps them.
#[test]
fn films_behind_a_file_that_goes_to_the_trash_wait_for_play() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    let file = player.root.path().join("current.wav");
    fs::remove_file(&file).unwrap();
    let source = MediaSource::local(&file);
    history(&session, HistoryAction::CommitTrashed { source });
    assert_eq!(session.snapshot().source, None);
    assert_eq!(titles(&session), ["Film", "Second"]);
    assert!(waits(&session));
    quits(session);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    assert!(waits(&session) && !opened(&engine));
}

/// A file waits in front and goes to the Trash. What is behind it waits in its place, until nothing is.
#[test]
fn what_is_behind_a_waiting_file_that_goes_to_the_trash_waits_in_its_place() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    let files = ["one.wav", "two.wav"].map(|name| player.root.path().join(name));
    for file in &files {
        fs::write(file, b"media").unwrap();
        let add = PlaylistAction::Queue {
            sources: vec![MediaSource::local(file)],
            mode: QueueMode::Append,
        };
        assert_eq!(act(&session, add), DispatchResult::Applied {});
    }
    act(&session, PlaylistAction::Remove { index: 0 });
    assert_eq!(titles(&session), ["one.wav", "two.wav"]);
    for (file, left) in files.iter().zip([&["two.wav"][..], &[]]) {
        assert!(waits(&session));
        fs::remove_file(file).unwrap();
        let source = MediaSource::local(file);
        history(&session, HistoryAction::CommitTrashed { source });
        assert_eq!(titles(&session), left);
    }
    assert!(!waits(&session));
}

/// With Shuffle the viewer takes out or moves another row. The films play next all the same.
#[test]
fn films_stay_next_with_shuffle_when_other_rows_go_or_move() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    let rest = (0..12).map(|n| {
        let url = format!("https://example.test/{n}.mkv");
        MediaSource::from_item(&PlaylistItem::Url(url))
    });
    let rest = PlaylistAction::Queue {
        sources: rest.collect(),
        mode: QueueMode::Append,
    };
    act(&session, rest);
    let shuffle = PlaylistAction::SetShuffle {
        enabled: true,
        seed: None,
    };
    act(&session, shuffle);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    let next = || {
        let state = lock(&session.shared.state);
        let list = state.playlist.list();
        let rows = list.upcoming().into_iter();
        let titles = rows.map(|row| state.playlist.entry_title(row).unwrap_or_default());
        titles.take(2).collect::<Vec<_>>()
    };
    assert_eq!(next(), ["Film", "Second"]);
    act(&session, PlaylistAction::Remove { index: 14 });
    assert_eq!(next(), ["Film", "Second"], "a row was taken out");
    act(&session, PlaylistAction::Move { from: 13, to: 5 });
    assert_eq!(next(), ["Film", "Second"], "a row was moved");
    act(&session, PlaylistAction::Move { from: 2, to: 1 });
    assert_eq!(next(), ["Second", "Film"], "one of the films was moved");
}

/// Several films wait, and one in the middle is taken out. The others keep the order that is shown.
#[test]
fn films_that_wait_keep_their_order_with_shuffle_when_one_is_taken_out() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    let shuffle = PlaylistAction::SetShuffle {
        enabled: true,
        seed: None,
    };
    act(&session, shuffle);
    session.dispatch(&Command::Close {});
    player.adds(&session, FILM);
    for n in 0..9 {
        let url = format!("https://example.test/{n}.mkv");
        let add = PlaylistAction::Queue {
            sources: vec![MediaSource::from_item(&PlaylistItem::Url(url))],
            mode: QueueMode::PlayNext,
        };
        assert_eq!(act(&session, add), DispatchResult::Applied {});
    }
    act(&session, PlaylistAction::Remove { index: 4 });
    let state = lock(&session.shared.state);
    let list = state.playlist.list();
    assert_eq!(list.upcoming_indexes(), (1..9).collect::<Vec<_>>());
}

/// The library is busy with something else when the viewer changes the rules. Nothing is asked of it
/// here before the titles are gone.
#[test]
fn a_new_policy_takes_the_titles_before_the_library_hears_of_it() {
    for open in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        if open {
            player.opens_a_file(&session, &engine);
        }
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        let rows = playlist(&session).items;
        let change = LibraryChange::Policy;
        act(&session, PlaylistAction::LibraryChanged { change });
        let shown = playlist(&session).items;
        assert_eq!(shown.len(), rows.len(), "the rows stay");
        for row in &shown[usize::from(open)..] {
            assert!(!["Film", "Second"].contains(&&*row.title), "{row:?}");
            let opens = okp_core::jellyfin::DirectStream::open(&row.source.location);
            assert!(opens.is_none(), "{row:?}");
        }
        assert!(!format!("{:?}", session.drain_events()).contains("Second"));
        // The same film once more: it still stands there once.
        player.library.lock().unwrap().policy(false);
        assert!(wait_for(|| playlist(&session).items == rows));
    }
}

/// The films of one viewer wait without a sign-in, and another one signs in.
#[test]
fn films_of_another_viewer_leave_when_somebody_else_signs_in() {
    for adds_first in [false, true] {
        let player = Player::new();
        let (session, _) = player.starts(true);
        player.adds(&session, SECOND);
        quits(session);

        let (session, _) = player.starts(false);
        assert!(wait_for(|| playlist(&session).items.len() == 1));
        *player.library.lock().unwrap() = Library::of("00000000000000000000000000000009");
        if adds_first {
            // Both stand in one queue, and it is kept like that.
            player.adds(&session, FILM);
            assert_eq!(playlist(&session).items.len(), 2);
            quits(session);
            let (session, _) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Film"]));
            assert!(waits(&session));
            let row = playlist(&session).items[0].source.location.clone();
            assert!(okp_core::jellyfin::DirectStream::open(&row).is_some());
            let told = format!("{:?}", session.drain_events());
            assert!(!told.contains("Second"), "{told}");
            continue;
        }
        let library = Arc::clone(&player.library);
        session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
            library.lock().unwrap().client.authorize_resume_pins(refs)
        })));
        assert!(wait_for(|| playlist(&session).items.is_empty()));
        assert!(!waits(&session));
        let told = format!("{:?}", session.drain_events());
        assert!(!told.contains("Second"), "{told}");
        quits(session);
        assert!(!video_document(player.root.path()).exists());
    }
}

/// The account of a private session ends with nothing said about it. What stands behind its film stays
/// in sight.
#[test]
fn a_file_behind_a_film_whose_account_ends_waits_in_its_place() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    player.adds(&session, FILM);
    let file = player.root.path().join("behind.wav");
    fs::write(&file, b"media").unwrap();
    let source = MediaSource::local(&file);
    let add = PlaylistAction::Queue {
        sources: vec![source.clone()],
        mode: QueueMode::Append,
    };
    assert_eq!(act(&session, add), DispatchResult::Applied {});
    player.library.lock().unwrap().signs_out();
    assert!(wait_for(|| playlist(&session).items.len() == 1));
    let state = playlist(&session);
    assert_eq!(state.items[0].source, source);
    assert_eq!(state.current_index, Some(0));
    assert!(waits(&session));
}

/// The sound and the subtitles that were chosen on the page are there after a private session, in the
/// address that the film has then.
#[test]
fn the_tracks_of_the_page_go_through_a_private_session() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    let row = player
        .library
        .lock()
        .unwrap()
        .play_next_without_subtitles(FILM);
    let add = PlaylistAction::Queue {
        sources: vec![MediaSource::from_item(&row)],
        mode: QueueMode::PlayNext,
    };
    assert_eq!(act(&session, add), DispatchResult::Applied {});
    let off = |session: &Session| {
        let row = playlist(session).items[0].source.location.clone();
        let options = okp_core::jellyfin::load_options(&row, None);
        (row, options.contains(&("sid", "no".to_owned())))
    };
    let (before, chosen) = off(&session);
    assert!(chosen);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    session.dispatch(&private(false));
    player.library.lock().unwrap().policy(false);
    assert!(wait_for(|| titles(&session) == ["Film"]));
    let (after, chosen) = off(&session);
    assert_ne!(before, after);
    assert!(chosen, "the choice is lost");
    // It is written nowhere.
    quits(session);
    let written = fs::read_to_string(video_document(player.root.path())).unwrap();
    assert!(!written.contains("sid") && !written.contains("subtitle"));
}

/// Films wait from before a private session. One that is added in it follows each thing that is opened
/// there until it plays.
#[test]
fn a_film_of_a_private_session_follows_more_than_one_open() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, FILM);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    for _ in 0..3 {
        session.dispatch(&Command::Close {});
        player.opens_a_file(&session, &engine);
        assert_eq!(titles(&session)[1..], ["Second"]);
    }
}

/// The library is still busy when the private session begins, and the films from before it have their
/// addresses. None of them follows what is opened there.
#[test]
fn a_film_from_before_a_private_session_follows_nothing_in_it() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, FILM);
    session.dispatch(&private(true));
    // Up Next shows the queue from before, to look at.
    assert!(wait_for(|| {
        let rows = playlist(&session).items;
        rows.len() == 1 && okp_core::jellyfin::is_resume_placeholder(&rows[0].source.location)
    }));
    player.opens_a_file(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 1);
    session.dispatch(&Command::Close {});
    session.dispatch(&private(false));
    player.library.lock().unwrap().policy(false);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

/// The viewer shows adult content, adds films and quits. The next start does not show it. They are still
/// this viewer's films.
#[test]
fn the_same_viewer_with_another_filter_keeps_the_films() {
    for through_private in [false, true] {
        let player = Player::new();
        let (session, _) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        let session = if through_private {
            session.dispatch(&private(true));
            player.library.lock().unwrap().policy(true);
            player.library.lock().unwrap().adult = false;
            session.dispatch(&private(false));
            player.library.lock().unwrap().policy(false);
            session
        } else {
            quits(session);
            player.library.lock().unwrap().adult = false;
            player.library.lock().unwrap().policy(false);
            player.starts(true).0
        };
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "{through_private}: {:?}",
            titles(&session)
        );
        assert!(waits(&session));
        // And back, over one more quit.
        quits(session);
        player.library.lock().unwrap().adult = true;
        player.library.lock().unwrap().policy(false);
        let (session, _) = player.starts(true);
        assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    }
}

/// One of the films is adult content, and that is switched off before the quit. The other one opens in
/// the next start, and the hidden one says nothing until it may.
#[test]
fn a_refused_film_keeps_no_other_from_opening_after_a_quit() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, LABELLED);
    player.adds(&session, FILM);
    act(
        &session,
        PlaylistAction::LibraryChanged {
            change: LibraryChange::Policy,
        },
    );
    player.library.lock().unwrap().adult = false;
    player.library.lock().unwrap().policy(false);
    let shown = |session: &Session| {
        let titles = titles(session);
        let hidden = titles.get(1).is_some_and(|it| it != "Labelled");
        titles.len() == 3 && titles[0] == "Film" && hidden && titles[2] == "Second"
    };
    assert!(wait_for(|| shown(&session)), "{:?}", titles(&session));
    quits(session);

    let (session, _) = player.starts(true);
    assert!(wait_for(|| shown(&session)), "{:?}", titles(&session));
    let row = playlist(&session).items[0].source.location.clone();
    assert!(okp_core::jellyfin::DirectStream::open(&row).is_some());
    assert!(!format!("{:?}", session.drain_events()).contains("Labelled"));
    player.library.lock().unwrap().adult = true;
    player.library.lock().unwrap().policy(false);
    assert!(wait_for(
        || titles(&session) == ["Film", "Labelled", "Second"]
    ));
}

/// The film in front is hidden by the rules of the viewer. The one behind it is of a profile that nobody
/// has signed in with yet. Play can open neither, and both go on waiting.
#[test]
fn play_past_a_refused_film_changes_nothing_when_the_next_one_waits_for_its_account() {
    for quit in [false, true] {
        let player = Player::new();
        let (session, _) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, LABELLED);
        quits(session);
        let root = player.root.path();
        let viewers = root.join("queue-resume-viewers.json");
        let of: std::collections::BTreeMap<String, String> =
            serde_json::from_str(&fs::read_to_string(&viewers).unwrap()).unwrap();
        let profile = of.into_keys().next().unwrap();
        fs::remove_file(&viewers).unwrap();
        let text = fs::read_to_string(video_document(root)).unwrap();
        let (front, second) = text.split_at(text.rfind(&profile).unwrap());
        let second = second.replacen(&profile, &"8".repeat(64), 1);
        fs::write(video_document(root), format!("{front}{second}")).unwrap();
        player.library.lock().unwrap().adult = false;
        player.library.lock().unwrap().policy(false);

        let (session, engine) = player.starts(true);
        let waits_behind_a_refused_one = || {
            let rows = playlist(&session).items;
            let front = rows.first().map(|it| it.source.to_item());
            let second = rows.get(1).map(|it| it.source.location.clone());
            front.is_some_and(|it| crate::playlist::is_refused(&it))
                && second.is_some_and(|it| okp_core::jellyfin::is_resume_placeholder(&it))
        };
        assert!(wait_for(waits_behind_a_refused_one));
        assert!(waits(&session));
        session.drain_events();
        let before = playlist(&session);
        assert_eq!(before.items.len(), 2);

        let result = session.dispatch(&Command::TogglePause {});
        assert_eq!(playlist(&session), before, "{result:?}");
        assert_eq!(result, DispatchResult::NoOp {});
        assert!(!opened(&engine));
        let said = format!("{:?}", session.drain_events());
        assert!(said.contains("waits for its sign-in"), "{said}");
        assert!(!said.contains("Skipped"), "{said}");
        if quit {
            quits(session);
            let text = fs::read_to_string(video_document(root)).unwrap();
            let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(saved["paths"].as_array().unwrap().len(), 2, "{text}");
            assert_eq!(saved["index"], 0);
        }
    }
}

/// The saved queue names a profile that nobody has signed in with in this run. Only the file beside it
/// can say whose it is.
#[test]
fn films_leave_only_when_it_is_known_that_they_are_another_viewers() {
    for known in [false, true] {
        let player = Player::new();
        let (session, _) = player.starts(true);
        player.adds(&session, FILM);
        quits(session);
        let root = player.root.path();
        let viewers = root.join("queue-resume-viewers.json");
        let written = fs::read_to_string(&viewers).unwrap();
        assert!(!written.contains("Viewer") && !written.contains(FILM));
        let of: std::collections::BTreeMap<String, String> =
            serde_json::from_str(&written).unwrap();
        let (profile, viewer) = of.into_iter().next().unwrap();
        // The same document of somebody else.
        let digit = if known { "7" } else { "8" };
        let (other, somebody) = (digit.repeat(64), "9".repeat(64));
        let document = fs::read_to_string(video_document(root)).unwrap();
        fs::write(video_document(root), document.replace(&profile, &other)).unwrap();
        if known {
            let mine = written
                .replace(&profile, &other)
                .replace(&viewer, &somebody);
            fs::write(&viewers, mine).unwrap();
        } else {
            fs::remove_file(&viewers).unwrap();
        }
        let (session, _) = player.starts(true);
        if known {
            assert!(wait_for(|| !viewers.exists()));
            assert!(playlist(&session).items.is_empty());
            assert!(!video_document(root).exists());
        } else {
            assert!(wait_for(|| playlist(&session).items.len() == 1));
            thread::sleep(Duration::from_millis(100));
            assert_eq!(playlist(&session).items.len(), 1);
            assert!(waits(&session));
        }
    }
}

/// The viewer changes the rules once more while the library still works at the change before. The end
/// of that one gives no title back.
#[test]
fn the_end_of_an_earlier_policy_gives_no_title_back() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    let says = || {
        let change = LibraryChange::Policy;
        act(&session, PlaylistAction::LibraryChanged { change });
    };
    says();
    let server = player.library.lock().unwrap().answers();
    let busy = server.lock().unwrap();
    let library = Arc::clone(&player.library);
    let first = thread::spawn(move || library.lock().unwrap().policy(false));
    assert!(wait_for(|| player.library.try_lock().is_err()));
    thread::sleep(Duration::from_millis(100)); // it has begun, and asks the server
    says();
    drop(busy);
    first.join().unwrap();
    thread::sleep(Duration::from_millis(50));
    assert!(!titles(&session).contains(&"Film".to_owned()));
    player.library.lock().unwrap().policy(false);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

/// The films get their addresses after a quit, and a new policy ends those before the player has them.
#[test]
fn addresses_that_a_policy_has_ended_are_asked_for_again() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    quits(session);
    let (session, _) = player.starts(false);
    let library = Arc::clone(&player.library);
    let first = std::sync::atomic::AtomicBool::new(true);
    session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
        let mut library = library.lock().unwrap();
        let streams = library.client.authorize_resume_pins(refs);
        if first.swap(false, Ordering::SeqCst) {
            library.policy(false);
        }
        streams
    })));
    assert!(wait_for(|| titles(&session) == ["Film"]));
    let row = playlist(&session).items[0].source.location.clone();
    assert!(okp_core::jellyfin::DirectStream::open(&row).is_some());
}

/// The film is hidden when its row gets a new address, and is allowed again later. The choice of its page
/// has waited for that.
#[test]
fn the_tracks_of_the_page_wait_for_a_film_that_is_hidden() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    let row = player
        .library
        .lock()
        .unwrap()
        .play_next_without_subtitles(FILM);
    let add = PlaylistAction::Queue {
        sources: vec![MediaSource::from_item(&row)],
        mode: QueueMode::PlayNext,
    };
    act(&session, add);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    session.dispatch(&private(false));
    player.library.lock().unwrap().hides(FILM);
    let row = || playlist(&session).items[0].source.location.clone();
    assert!(wait_for(|| {
        let row = row();
        okp_core::jellyfin::is_unavailable_playlist_stream(&row)
            && !okp_core::jellyfin::is_resume_placeholder(&row)
    }));
    // Nothing opens with it yet, so what was picked before may go along.
    let names = |row: String| okp_core::jellyfin::names_tracks(&row);
    assert_eq!(names(row()), (false, false));
    player.library.lock().unwrap().hides("");
    assert!(wait_for(|| titles(&session) == ["Film"]));
    assert_eq!(names(row()), (false, true));
    let options = okp_core::jellyfin::load_options(&row(), None);
    assert!(options.contains(&("sid", "no".to_owned())), "{options:?}");
}

/// The viewer picked subtitles in the film before. The next one has a choice of its own, made on its page.
#[test]
fn tracks_picked_before_do_not_go_before_the_page_of_a_film() {
    for chosen in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        let tracks = |state: &mut Observation| {
            let track = |id| okp_mpv::Track {
                id,
                kind: okp_mpv::TrackKind::Subtitle,
                selected: id == 1,
                external: false,
                external_filename: None,
                default: id == 1,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: None,
                lang: Some("eng".to_owned()),
                codec: Some("subrip".to_owned()),
                audio_channels: None,
            };
            state.tracks = vec![track(1), track(2)];
        };
        engine.publish(tracks, vec![]);
        player.opens_a_file(&session, &engine);
        let pick = Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: Some(2),
        };
        assert!(wait_for(|| session.snapshot().tracks.len() == 2));
        session.dispatch(&pick);
        let mut library = player.library.lock().unwrap();
        let row = if chosen {
            library.play_next_without_subtitles(FILM)
        } else {
            library.play_next(FILM)
        };
        drop(library);
        let add = PlaylistAction::Queue {
            sources: vec![MediaSource::from_item(&row)],
            mode: QueueMode::PlayNext,
        };
        act(&session, add);
        act(&session, PlaylistAction::Next {});
        let picks = || {
            let sent = engine.forwarded().into_iter();
            sent.filter(|it| *it == pick).count()
        };
        assert_eq!(picks(), 1);
        engine.publish(tracks, vec![file_loaded()]);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        session.snapshot();
        assert_eq!(picks(), if chosen { 1 } else { 2 }, "chosen: {chosen}");
    }
}
