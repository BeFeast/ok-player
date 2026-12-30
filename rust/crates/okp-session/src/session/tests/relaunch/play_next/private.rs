//! #1827: a private session begins while something plays, and films of Play Next wait behind it. What
//! plays may close with the library. The films come back when the private session is over.
use super::*;
use crate::playlist::LibraryChange;

fn act(session: &Session, action: PlaylistAction) -> DispatchResult {
    session.dispatch(&Command::Playlist { action })
}

fn waits(session: &Session) -> bool {
    playlist(session).waiting_at.is_some()
}

/// As the shell does it: the session first, and then the library, which has nothing of before there.
fn begins(player: &Player, session: &Session) {
    session.dispatch(&private(true));
    let change = LibraryChange::PrivateSession;
    act(session, PlaylistAction::LibraryChanged { change });
    player.library.lock().unwrap().policy(true);
}

fn ends(player: &Player, session: &Session) {
    session.dispatch(&private(false));
    player.library.lock().unwrap().policy(false);
}

/// "Film" of the library plays, and "Second" comes after it.
fn plays_a_film(player: &Player) -> (Session, Arc<FakeState>) {
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    session.dispatch(&Command::TogglePause {});
    report_loaded(&session, &engine);
    (session, engine)
}

/// The film closes with the library. Those behind it are in sight without a title, and wait again after
/// the private session, also when the player quits in it.
#[test]
fn films_behind_a_film_that_closes_come_back_after_a_private_session() {
    for quits_in_it in [false, true] {
        let player = Player::new();
        let (session, engine) = plays_a_film(&player);
        begins(&player, &session);
        assert!(session.snapshot().source.is_none());
        assert!(wait_for(|| playlist(&session).items.len() == 1));
        assert_ne!(titles(&session), ["Second"]);
        // What is opened there has none of them behind it.
        player.opens_a_file(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 1);
        session.dispatch(&Command::Close {});
        if quits_in_it {
            quits(session);
            player.library.lock().unwrap().policy(false);
            let (session, _) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Second"]));
            assert!(waits(&session));
        } else {
            ends(&player, &session);
            assert!(wait_for(|| titles(&session) == ["Second"]));
            assert!(waits(&session));
            quits(session);
            let (session, _) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Second"]));
        }
    }
}

/// A file plays on in the private session, and over its end. The films wait until it is closed, once.
#[test]
fn films_behind_a_file_that_plays_on_wait_for_the_end_of_it() {
    for told in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::SetShuffle {
                enabled: true,
                seed: None,
            },
        });
        player.opens_a_file(&session, &engine);
        let films = [SECOND, FILM];
        for film in films {
            player.adds(&session, film);
        }
        if told {
            begins(&player, &session);
        } else {
            session.dispatch(&private(true));
        }
        assert!(session.snapshot().source.is_some());
        assert_eq!(playlist(&session).items.len(), 1);
        ends(&player, &session);
        assert_eq!(playlist(&session).items.len(), 1);
        session.dispatch(&Command::Close {});
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "{:?}",
            titles(&session)
        );
        assert!(waits(&session));
        // They follow the next file, each of them once and in their order.
        player.opens_a_file(&session, &engine);
        assert_eq!(titles(&session)[1..], ["Film", "Second"]);
    }
}

/// The films came back from the last start, and then a private session begins.
#[test]
fn films_of_the_last_start_come_back_after_a_private_session() {
    let player = Player::new();
    let (session, _) = plays_a_film(&player);
    quits(session);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
    report_loaded(&session, &engine);
    begins(&player, &session);
    ends(&player, &session);
    assert!(wait_for(|| titles(&session) == ["Second"]));
    assert!(waits(&session));
}
