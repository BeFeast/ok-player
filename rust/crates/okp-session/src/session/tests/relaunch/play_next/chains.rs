//! #1827: what becomes of Play Next when the queue goes through more than one thing: it plays to the
//! end, the rules or the account change, the player quits.
use super::*;
use crate::playlist::LibraryChange;

fn play(session: &Session, engine: &FakeState) {
    let result = session.dispatch(&Command::TogglePause {});
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    report_loaded(session, engine);
}

fn ends(session: &Session, engine: &FakeState) {
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    session.dispatch(&Command::Close {});
}

fn act(session: &Session, action: PlaylistAction) -> DispatchResult {
    session.dispatch(&Command::Playlist { action })
}

fn says(session: &Session, change: LibraryChange) -> DispatchResult {
    act(session, PlaylistAction::LibraryChanged { change })
}

fn waits(session: &Session) -> bool {
    playlist(session).waiting_at.is_some()
}

fn playing(session: &Session) -> Option<MediaSource> {
    session.snapshot().source
}

/// What was watched does not come back, neither at once nor in the next launch.
#[test]
fn a_film_that_has_played_does_not_wait_again() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, FILM);
    play(&session, &engine);
    ends(&session, &engine);
    assert_eq!(titles(&session), [""; 0]);
    quits(session);
    assert!(!video_document(player.root.path()).exists());

    // Two of them, and the first one is closed in the middle.
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    play(&session, &engine);
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Second"]);
    quits(session);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Second"]));
    // The one that plays is not put behind the next one.
    play(&session, &engine);
    player.opens_a_file(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 1);
}

/// Play was pressed, and the viewer took it back before the film was there.
#[test]
fn a_film_that_did_not_come_to_play_goes_on_waiting() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Film", "Second"]);
    assert!(waits(&session));
}

/// Play was pressed, and the stream broke before its first picture. A quit beside the card keeps the
/// films, and the next launch opens nothing by itself.
#[test]
fn a_film_that_fails_before_it_plays_goes_on_waiting_after_a_quit() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    let result = session.dispatch(&Command::TogglePause {});
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    fail(&session, &engine);
    quits(session);
    let root = player.root.path();
    assert!(video_document(root).exists() && !shared(root).exists());

    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    assert!(waits(&session) && !opened(&engine));
}

/// The rows have other addresses after a private session. Play works, and a quit keeps them.
#[test]
fn films_that_wait_go_through_a_private_session() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    session.dispatch(&private(false));
    player.library.lock().unwrap().policy(false);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    assert!(waits(&session));
    play(&session, &engine);
    let first = playlist(&session).items[0].source.clone();
    assert_eq!(playing(&session), Some(first));
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Second"]);
    // The quit comes in the private session itself.
    session.dispatch(&private(true));
    player.library.lock().unwrap().policy(true);
    quits(session);
    player.library.lock().unwrap().policy(false);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Second"]));
}

/// The viewer switches adult content, or hides a library that has nothing to do with these films.
#[test]
fn a_new_policy_takes_nothing_out() {
    let player = Player::new();
    for open in [true, false] {
        let (session, engine) = player.starts(true);
        if open {
            player.opens_a_file(&session, &engine);
        }
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        let before = playlist(&session).items;
        for _ in 0..2 {
            says(&session, LibraryChange::Policy);
            player.library.lock().unwrap().policy(false);
            assert!(wait_for(|| playlist(&session).items == before), "{open}");
        }
        assert_eq!(playlist(&session).waiting_at.is_some(), !open);
        if !open {
            play(&session, &engine);
            // The one that plays goes on.
            says(&session, LibraryChange::Policy);
            assert_eq!(playlist(&session).items.len(), before.len());
            assert_eq!(session.snapshot().status, Status::Playing);
            player.library.lock().unwrap().policy(false);
            assert!(wait_for(|| playlist(&session).items == before));
        }
    }
}

/// #1667: losing the policy request and losing only the title check both
/// leave Play Next in this session, with its order and edition pins intact.
#[test]
fn play_next_recovers_from_an_outage_during_a_policy_change_without_relaunch() {
    use okp_core::jellyfin::{DirectStream, added_row_lives, resume_pin, server_unavailable};

    for needs_views in [true, false] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        let sources = || {
            playlist(&session)
                .items
                .into_iter()
                .map(|row| row.source.location)
                .collect::<Vec<_>>()
        };
        let original = sources();
        assert_eq!(original.len(), 2);
        let pins: Vec<_> = original
            .iter()
            .map(|url| resume_pin(url).unwrap())
            .collect();
        says(&session, LibraryChange::Policy);
        {
            let mut library = player.library.lock().unwrap();
            library.adult = !needs_views;
            library.fails(503);
        }
        assert!(wait_for(|| !titles(&session).contains(&"Film".to_owned())));
        assert_eq!(sources(), original);
        for url in &original {
            assert!(added_row_lives(url));
            assert!(DirectStream::open(url).is_none());
            if !needs_views {
                assert!(server_unavailable(url).is_some());
            }
        }
        player.library.lock().unwrap().is_away(false);
        if needs_views {
            // The shell retries the outstanding policy. No decoder may bypass it.
            assert!(DirectStream::open(&original[0]).is_none());
            player.library.lock().unwrap().policy(false);
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        }
        assert_eq!(sources(), original);
        for (url, (_, item, edition)) in original.iter().zip(pins) {
            assert!(DirectStream::open(url).is_some());
            let (_, restored, cut) = resume_pin(url).unwrap();
            assert_eq!((restored, cut), (item, edition));
        }
        play(&session, &engine);
        assert_eq!(playing(&session).unwrap().location, original[0]);
        assert_eq!(sources(), original);
    }
}

/// The server is away or lets nobody in while the rules change, and the viewer quits.
#[test]
fn a_quit_while_the_policy_is_owed_keeps_the_films() {
    for (restored, status) in [(false, 503), (true, 503), (false, 403), (true, 403)] {
        let player = Player::new();
        let (mut session, _) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        if restored {
            quits(session);
            session = player.starts(true).0;
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        }
        says(&session, LibraryChange::Policy);
        player.library.lock().unwrap().fails(status);
        let named = || titles(&session).concat().contains("Film");
        assert!(wait_for(|| !named()), "{status} {restored}");
        assert_eq!(playlist(&session).items.len(), 2);
        quits(session);
        player.library.lock().unwrap().fails(0);
        let (session, _) = player.starts(true);
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "{status} {restored}"
        );
    }
}

/// The policy hides a film. It says nothing of itself and is passed over, and comes back with the policy
/// that allows it, also after a quit.
#[test]
fn a_hidden_film_keeps_its_row_and_is_passed_over() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    player.library.lock().unwrap().hides(FILM);
    let hidden = |session: &Session| {
        let titles = titles(session);
        titles.len() == 2 && titles.contains(&"Second".into()) && !titles.contains(&"Film".into())
    };
    assert!(wait_for(|| hidden(&session)), "{:?}", titles(&session));
    quits(session);
    let written = fs::read_to_string(video_document(player.root.path())).unwrap();
    assert!(!written.contains("\"Film\"") && written.matches("edition").count() == 2);

    let (session, engine) = player.starts(true);
    assert!(wait_for(|| hidden(&session)));
    player.library.lock().unwrap().hides("");
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    player.library.lock().unwrap().hides(FILM);
    assert!(wait_for(|| hidden(&session)));
    session.drain_events();
    play(&session, &engine);
    let second = playlist(&session).items[1].source.clone();
    assert_eq!(playing(&session), Some(second));
    let told = session.drain_events();
    assert!(
        format!("{told:?}").contains("Skipped a title that is not available"),
        "{told:?}"
    );
    // It has not played, so it goes on waiting.
    session.dispatch(&Command::Close {});
    assert_eq!(playlist(&session).items.len(), 1);
    player.library.lock().unwrap().hides("");
    assert!(wait_for(|| titles(&session) == ["Film"]));
    assert!(waits(&session));
}

/// The shell says it before the library is told, so nothing of the account is shown once more.
#[test]
fn a_sign_out_takes_every_film_of_the_library_at_once() {
    for (plays, behind) in [(false, false), (true, false), (false, true)] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        if behind {
            player.opens_a_file(&session, &engine);
        }
        if plays {
            play(&session, &engine);
        }
        session.drain_events();
        {
            // The shell has not fetched the last list yet.
            let mut state = lock(&session.shared.state);
            let before = state.playlist_state();
            state.queue.set_playlist(before);
        }
        says(&session, LibraryChange::SignedOut);
        assert_eq!(playlist(&session).items.len(), usize::from(behind));
        assert!(!waits(&session));
        assert!(!format!("{:?}", session.drain_events()).contains("Second"));
        player.library.lock().unwrap().signs_out();
        quits(session);
        assert!(!video_document(player.root.path()).exists());
        let (session, _) = player.starts(true);
        thread::sleep(Duration::from_millis(50));
        assert!(
            !playlist(&session)
                .items
                .iter()
                .any(|row| { row.source.location.starts_with("okpjellyfin") })
        );
    }
}

/// After a launch the waiting films have addresses of their own: another playlist does not end them.
#[test]
fn a_saved_playlist_that_is_opened_after_a_launch_keeps_the_films_behind_it() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    quits(session);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film"]));
    let (batch, row) = player.library.lock().unwrap().prepares(SECOND);
    let sources = vec![MediaSource::from_item(&row)];
    let result = act(
        &session,
        PlaylistAction::OpenSaved {
            sources,
            index: 0,
            youtube_titles: Vec::new(),
        },
    );
    assert!(matches!(result, DispatchResult::Accepted { .. }));
    player.library.lock().unwrap().activates(&batch);
    report_loaded(&session, &engine);
    assert_eq!(titles(&session), ["Second", "Film"]);
    quits(session);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Second", "Film"]));
}

/// A file or a page behind a waiting film stays when that film is taken out, and waits in its place.
#[test]
fn what_is_behind_a_film_that_is_taken_out_waits_in_its_place() {
    let page = "https://www.youtube.com/watch?v=abcdefghijk";
    for rest in ["file", "page"] {
        let player = Player::new();
        let (session, _) = player.starts(true);
        player.adds(&session, SECOND);
        let file = player.root.path().join("behind.wav");
        fs::write(&file, b"media").unwrap();
        let source = if rest == "file" {
            MediaSource::local(&file)
        } else {
            MediaSource::from_item(&PlaylistItem::Url(page.into()))
        };
        let add = PlaylistAction::Queue {
            sources: vec![source.clone()],
            mode: QueueMode::PlayNext,
        };
        assert_eq!(act(&session, add), DispatchResult::Applied {});
        // One more film goes in front of all of it.
        player.adds(&session, FILM);
        let sources = |session: &Session| -> Vec<_> {
            let rows = playlist(session).items.into_iter();
            rows.map(|row| row.source.location).collect()
        };
        assert_eq!(playlist(&session).items.len(), 3, "{rest}");
        assert_eq!(sources(&session)[2], source.location, "{rest}");
        for left in [2, 1] {
            let remove = PlaylistAction::Remove { index: 0 };
            assert_eq!(act(&session, remove), DispatchResult::Applied {});
            assert_eq!(playlist(&session).items.len(), left);
            assert!(waits(&session), "{rest}: {left}");
        }
        assert_eq!(sources(&session), [&*source.location]);
        quits(session);
        let (session, engine) = player.starts(true);
        assert!(wait_for(|| sources(&session) == [&*source.location]));
        assert!(waits(&session) && !opened(&engine), "{rest}");
        session.dispatch(&Command::TogglePause {});
        assert_eq!(playing(&session), Some(source), "{rest}");
    }
}

/// Shuffle does not deal the films anew that were put into an order one by one.
#[test]
fn films_that_wait_keep_their_order_with_shuffle() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    let shuffle = PlaylistAction::SetShuffle {
        enabled: true,
        seed: None,
    };
    act(&session, shuffle);
    let add = |n: usize| {
        let url = format!("https://example.test/{n}.mkv");
        act(
            &session,
            PlaylistAction::Queue {
                sources: vec![MediaSource::from_item(&PlaylistItem::Url(url))],
                mode: QueueMode::PlayNext,
            },
        )
    };
    session.dispatch(&Command::Close {});
    player.adds(&session, SECOND);
    (0..8).for_each(|n| assert_eq!(add(n), DispatchResult::Applied {}));
    player.adds(&session, FILM);
    act(&session, PlaylistAction::Remove { index: 0 });
    let order = || {
        let state = lock(&session.shared.state);
        let list = state.playlist.list();
        (list.shuffle(), list.upcoming_indexes().to_vec())
    };
    assert_eq!(order(), (true, (1..9).collect()));
}
