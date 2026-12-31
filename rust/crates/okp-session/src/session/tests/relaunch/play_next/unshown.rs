//! #1827: films of Play Next beside a saved queue that this launch could not show, and in a private
//! session that began with nothing open.
use super::private::{act, begins, ends, switches, waits};
use super::*;
use crate::playlist::tests::LABELLED;
use crate::session::relaunch::Read;

/// The last launch stopped in "Film", which is hidden now. Its queue is on the disk, and not to be seen.
fn hidden(player: &Player) -> (Session, Arc<FakeState>) {
    let (session, engine) = player.starts(true);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    report_loaded(&session, &engine);
    quits(session);
    player.library.lock().unwrap().hides(FILM);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
    assert!(wait_for(|| shared(player.root.path()).exists()));
    assert_eq!(titles(&session), [] as [&str; 0]);
    (session, engine)
}

/// The film is allowed again, and the shell says so to the session as after every new policy.
fn allows(player: &Player, session: &Session) {
    player.library.lock().unwrap().hides("");
    let library = Arc::clone(&player.library);
    session.set_jellyfin_authorizer(Some(Arc::new(move |refs| {
        library.lock().unwrap().client.authorize_resume_pins(refs)
    })));
}

/// The queue of the last launch comes back in the next one.
fn comes_back(player: &Player, said: &str) {
    player.library.lock().unwrap().hides("");
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film"]), "{said}");
    assert!(!waits(&session), "{said}: it is the one that played");
}

#[test]
fn a_saved_queue_that_may_be_shown_again_opens_over_no_film_that_waits() {
    let player = Player::new();
    let (session, engine) = hidden(&player);
    player.adds(&session, SECOND);
    allows(&player, &session);
    assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(titles(&session), ["Second"]);
    assert!(waits(&session) && !opened(&engine));
    assert!(shared(player.root.path()).exists());

    // With nothing in its way it comes back, as before.
    let player = Player::new();
    let (session, _) = hidden(&player);
    allows(&player, &session);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

#[test]
fn a_film_that_waits_leaves_the_saved_queue_that_a_private_session_put_off() {
    for told in [false, true] {
        for taken_out in [false, true] {
            let said = format!("told: {told}, taken out: {taken_out}");
            let player = Player::new();
            let (session, _) = hidden(&player);
            switches(&player, &session, true, told);
            switches(&player, &session, false, told);
            player.adds(&session, SECOND);
            assert!(waits(&session), "{said}");
            if taken_out {
                act(&session, PlaylistAction::Remove { index: 0 });
                assert_eq!(titles(&session), [] as [&str; 0], "{said}");
                assert!(shared(player.root.path()).exists(), "{said}");
            }
            quits(session);
            assert!(shared(player.root.path()).exists(), "{said}");
            comes_back(&player, &said);
        }
    }
}

/// A new queue plays, so the hidden one is over, and a private session keeps the films of the new one.
#[test]
fn films_behind_one_that_plays_outlast_a_private_session_beside_a_hidden_queue() {
    for told in [false, true] {
        let player = Player::new();
        let (session, engine) = hidden(&player);
        player.adds(&session, SECOND);
        player.adds(&session, LABELLED);
        session.dispatch(&Command::TogglePause {});
        report_loaded(&session, &engine);
        assert_eq!(titles(&session), ["Labelled", "Second"]);
        switches(&player, &session, true, told);
        assert!(!titles(&session).contains(&"Second".into()), "{told}");
        switches(&player, &session, false, told);
        session.dispatch(&Command::Close {});
        assert!(wait_for(|| titles(&session) == ["Second"]), "{told}");
        assert!(waits(&session), "{told}");
    }
}

/// The session begins with nothing open. What was added there waits again when the film or file before it
/// is closed, and goes with the session. It costs no saved queue.
#[test]
fn films_of_a_private_session_wait_when_the_one_before_them_is_closed() {
    for file in [false, true] {
        let player = Player::new();
        let (session, engine) = hidden(&player);
        begins(&player, &session);
        player.adds(&session, SECOND);
        if file {
            player.opens_a_file(&session, &engine);
        } else {
            player.adds(&session, LABELLED);
            session.dispatch(&Command::TogglePause {});
            report_loaded(&session, &engine);
        }
        assert_eq!(titles(&session)[1..], ["Second"], "file: {file}");
        session.dispatch(&Command::Close {});
        assert_eq!(titles(&session), ["Second"], "file: {file}");
        assert!(waits(&session), "file: {file}");
        ends(&player, &session);
        assert_eq!(titles(&session), [] as [&str; 0], "file: {file}");
        let mode = RepeatMode::All;
        act(&session, PlaylistAction::SetRepeat { mode });
        assert!(shared(player.root.path()).exists(), "file: {file}");
        quits(session);
        comes_back(&player, &format!("file: {file}"));
    }
}

/// Nobody has signed in since the start, so the film from before has no title and does not open.
#[test]
fn a_film_without_its_account_follows_nothing_in_a_private_session() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, FILM);
    quits(session);
    let (session, engine) = player.starts(false);
    assert!(wait_for(|| waits(&session)));
    session.dispatch(&private(true));
    assert_eq!(playlist(&session).items.len(), 1, "it is there to look at");
    player.opens_a_file(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 1);
    session.dispatch(&Command::Close {});
    session.dispatch(&private(false));
    assert_eq!(playlist(&session).items.len(), 1);
    assert!(waits(&session));
    quits(session);
    let (session, _) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film"]));
}

/// The queue that waits for Play is still being read, from a slow disk, when a film is added. It is not
/// shown over that film, and it is not lost either, whether the read has answered or not.
#[test]
fn a_film_that_is_added_during_the_read_leaves_the_queue_that_waits() {
    use okp_core::queue_resume::{Slot, waiting};
    for answered in [false, true] {
        for end in ["quit", "taken out", "played", "opened"] {
            let said = format!("answered: {answered}, {end}");
            let player = Player::new();
            let (session, _) = player.starts(true);
            player.adds(&session, FILM);
            quits(session);
            let root = player.root.path();
            assert!(video_document(root).exists(), "{said}");

            let (session, engine) = player.starts_without_a_queue(true);
            let read = lock(&session.shared.state).relaunch.start_reading_page();
            let stored = waiting(root, Slot::YouTube).unwrap().unwrap();
            let queue = stored.read().unwrap().unwrap();
            player.adds(&session, SECOND);
            if answered {
                assert!(read.send(Read::Queue(queue.clone())).is_ok());
                session.shared.signal.notify();
                assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
            }
            assert_eq!(titles(&session), ["Second"], "{said}");
            assert!(waits(&session) && !opened(&engine), "{said}");
            if end == "played" || end == "opened" {
                // That is a new queue, and what waits after it is kept as ever.
                if end == "opened" {
                    player.opens_a_file(&session, &engine);
                } else {
                    session.dispatch(&Command::TogglePause {});
                    report_loaded(&session, &engine);
                }
                assert!(wait_for(|| !video_document(root).exists()), "{said}");
                if end == "opened" {
                    let file = playlist(&session).items[0].source.clone();
                    trash(&session, file);
                } else {
                    session.dispatch(&Command::Close {});
                }
                let left = if end == "opened" {
                    "Second"
                } else {
                    "Labelled"
                };
                if end == "played" {
                    player.adds(&session, LABELLED);
                }
                assert_eq!(titles(&session), [left], "{said}");
                quits(session);
                let (session, _) = player.starts(true);
                assert!(wait_for(|| titles(&session) == [left]), "{said}");
                continue;
            }
            if end == "taken out" {
                act(&session, PlaylistAction::Remove { index: 0 });
                assert_eq!(titles(&session), [] as [&str; 0], "{said}");
                assert!(video_document(root).exists(), "{said}");
                if !answered {
                    // Nothing is in its way any more.
                    assert!(read.send(Read::Queue(queue)).is_ok());
                    session.shared.signal.notify();
                    assert!(wait_for(|| playlist(&session).items.len() == 1), "{said}");
                    assert!(waits(&session), "{said}");
                }
            }
            quits(session);
            let (session, engine) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Film"]), "{said}");
            assert!(waits(&session) && !opened(&engine), "{said}");
        }
    }
}
