//! #1827: the player quits while a film plays, and the films of Play Next behind it have not been seen.
//! After the start they go on waiting as if nobody had quit.
use super::*;

fn fail(session: &Session, engine: &FakeState) {
    engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
}

const MARKS: &str = "queue-resume-play-next.json";

fn act(session: &Session, action: PlaylistAction) -> DispatchResult {
    session.dispatch(&Command::Playlist { action })
}

fn waits(session: &Session) -> bool {
    playlist(session).waiting_at.is_some()
}

/// A file plays, "Film" and "Second" come after it, and the player quits.
fn quits_in_a_file(player: &Player) {
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    quits(session);
}

/// The next start, with the file open again and both films behind it.
fn comes_back(player: &Player) -> (Session, Arc<FakeState>) {
    let (session, engine) = player.starts(true);
    assert!(wait_for(
        || titles(&session).get(1..) == Some(&["Film".into(), "Second".into()])
    ));
    report_loaded(&session, &engine);
    (session, engine)
}

#[test]
fn films_behind_the_one_that_came_back_go_on_waiting() {
    let player = Player::new();
    quits_in_a_file(&player);
    // Closed.
    let (session, _) = comes_back(&player);
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Film", "Second"]);
    assert!(waits(&session));

    // The viewer goes past the first one, and closes the second.
    let player = Player::new();
    quits_in_a_file(&player);
    let (session, engine) = comes_back(&player);
    let result = act(&session, PlaylistAction::Jump { index: 2 });
    assert!(matches!(result, DispatchResult::Accepted { .. }));
    report_loaded(&session, &engine);
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Film"]);
    assert!(waits(&session));

    // Another file is opened.
    let player = Player::new();
    quits_in_a_file(&player);
    let (session, engine) = comes_back(&player);
    player.opens_a_file(&session, &engine);
    assert_eq!(titles(&session)[1..], ["Film", "Second"]);
}

/// The film itself is one of the library, and the viewer signs in by hand after the start. The first
/// time nobody does, and the player quits again.
#[test]
fn films_go_on_waiting_when_the_sign_in_comes_later() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    report_loaded(&session, &engine);
    quits(session);
    let root = player.root.path();
    let written = fs::read_to_string(root.join(MARKS)).unwrap();
    for secret in ["okpjellyfin", "Second", "test-token"] {
        assert!(!written.contains(secret), "{written}");
    }

    let (session, engine) = player.starts(false);
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    assert!(!opened(&engine));
    quits(session);

    let (session, engine) = player.starts(false);
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    let library = Arc::clone(&player.library);
    session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
        library.lock().unwrap().client.authorize_resume_pins(refs)
    })));
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    report_loaded(&session, &engine);
    session.dispatch(&Command::Close {});
    // The one that has played is not added again.
    assert_eq!(titles(&session), ["Second"]);
    assert!(waits(&session));
}

/// A film of an ordinary queue is not one of Play Next after a start either.
#[test]
fn only_films_of_play_next_wait_after_a_start() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    let (batch, row) = player.library.lock().unwrap().prepares(SECOND);
    let file = player.root.path().join("current.wav");
    fs::write(&file, b"media").unwrap();
    let sources = vec![MediaSource::local(&file), MediaSource::from_item(&row)];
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
    player.adds(&session, FILM);
    quits(session);
    let (session, _) = comes_back(&player);
    session.dispatch(&Command::Close {});
    assert_eq!(titles(&session), ["Film"]);
}

/// The queue is forgotten with the history, and nothing about its films stays on the disk.
#[test]
fn the_marks_of_the_films_go_with_the_queue() {
    let player = Player::new();
    quits_in_a_file(&player);
    let marks = player.root.path().join(MARKS);
    assert!(marks.exists());
    let (session, _) = comes_back(&player);
    session.dispatch(&Command::History {
        action: HistoryAction::Clear {},
    });
    assert!(!marks.exists());
    quits(session);
    assert!(!marks.exists());
}

/// The server goes away while a film plays, Retry finds it still away, and the player quits beside the
/// card. With a queue of this start and with one of the last.
#[test]
fn a_retry_while_the_server_is_away_loses_no_queue() {
    for restored in [false, true] {
        let said = format!("restored: {restored}");
        let player = Player::new();
        let (mut session, mut engine) = player.starts(true);
        player.adds(&session, SECOND);
        player.adds(&session, FILM);
        session.dispatch(&Command::TogglePause {});
        report_loaded(&session, &engine);
        if restored {
            quits(session);
            (session, engine) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
            report_loaded(&session, &engine);
        }
        player.library.lock().unwrap().is_away(true);
        fail(&session, &engine);
        let retry = act(&session, PlaylistAction::Jump { index: 0 });
        assert!(matches!(retry, DispatchResult::Accepted { .. }), "{said}");
        // What the engine does with the address.
        let film = |session: &Session| playlist(session).items[0].source.location.clone();
        let opened_with = film(&session);
        assert!(okp_core::jellyfin::DirectStream::open(&opened_with).is_none());
        assert!(okp_core::jellyfin::server_unavailable(&opened_with).is_some());
        fail(&session, &engine);
        quits(session);

        // The next start does not reach the server either.
        assert!(shared(player.root.path()).exists(), "{said}");
        let (session, engine) = player.starts(true);
        assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
        assert!(!opened(&engine), "{said}");
        quits(session);

        player.library.lock().unwrap().is_away(false);
        let (session, engine) = player.starts(true);
        assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        report_loaded(&session, &engine);
        session.dispatch(&Command::Close {});
        assert_eq!(titles(&session), ["Second"], "{said}");
    }
}

/// A film that has played stands in a queue that waits, with one of Play Next in front of it. After a
/// start it is still one that has played.
#[test]
fn a_film_that_has_played_does_not_wait_after_a_start_either() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    report_loaded(&session, &engine);
    act(&session, PlaylistAction::Next {});
    // The second one has not come to play, and the player quits.
    fail(&session, &engine);
    let marked = |session: &Session| {
        let state = lock(&session.shared.state);
        let rows = state.playlist.list().items().to_vec();
        rows.iter().filter(|it| state.playlist.waits(it)).count()
    };
    assert_eq!(marked(&session), 1);
    let queue = {
        let state = lock(&session.shared.state);
        let list = state.playlist.list().clone();
        okp_core::queue_resume::ResumeQueue::capture_for_play(&list, 0.0).unwrap()
    };
    drop(session);
    let root = player.root.path();
    assert_eq!(queue.index, 1);
    let queue = queue.with_play_next(&[1]);
    let slot = okp_core::queue_resume::Slot::YouTube;
    okp_core::queue_resume::clear(root).unwrap();
    okp_core::queue_resume::prepare_in(root, slot, &queue)
        .unwrap()
        .commit()
        .unwrap();
    queue.save_play_next(root).unwrap();
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    assert_eq!(marked(&session), 1);
}
