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

/// A file plays from before the private session until after it, with "Second" and, if `both`, "Film"
/// behind it. `told`: the library has heard of the session, as it does on a Mac.
fn plays_through(told: bool, both: bool) -> (Player, Session, Arc<FakeState>) {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.opens_a_file(&session, &engine);
    player.adds(&session, SECOND);
    if both {
        player.adds(&session, FILM);
    }
    if told {
        begins(&player, &session);
    } else {
        session.dispatch(&private(true));
    }
    assert!(session.snapshot().source.is_some());
    if told {
        ends(&player, &session);
    } else {
        session.dispatch(&private(false));
    }
    (player, session, engine)
}

fn sources(paths: &[PathBuf]) -> Vec<MediaSource> {
    paths.iter().map(|path| MediaSource::local(path)).collect()
}

fn behind_the_first(session: &Session) -> Vec<String> {
    titles(session).into_iter().skip(1).collect()
}

/// Whatever is opened next has the films behind it, and they wait again when it is closed.
#[test]
fn films_follow_what_is_opened_after_a_private_session() {
    let kinds = ["open", "saved", "title", "file", "files", "link"];
    for (kind, told) in kinds.into_iter().flat_map(|it| [(it, false), (it, true)]) {
        let said = format!("{kind}, told: {told}");
        let (player, session, engine) = plays_through(told, true);
        let folder = player.root.path().join("next");
        fs::create_dir(&folder).unwrap();
        let next = [folder.join("a.wav"), folder.join("b.wav")];
        let count = if matches!(kind, "files") { 2 } else { 1 };
        for file in &next[..count] {
            fs::write(file, b"media").unwrap();
        }
        let source = MediaSource::local(&next[0]);
        let open = |source| Command::Open {
            source,
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        };
        let command = match kind {
            "open" => open(source),
            "link" => open(MediaSource::url("https://example.com/next.mp4")),
            "saved" => Command::Playlist {
                action: PlaylistAction::OpenSaved {
                    sources: vec![source],
                    index: 0,
                    youtube_titles: Vec::new(),
                },
            },
            "title" => Command::Playlist {
                action: PlaylistAction::OpenTitle {
                    source,
                    resume_from: None,
                },
            },
            _ => Command::Playlist {
                action: PlaylistAction::Open {
                    sources: sources(&next[..count]),
                    subtitles: Vec::new(),
                },
            },
        };
        let result = session.dispatch(&command);
        assert!(
            matches!(
                result,
                DispatchResult::Accepted { .. } | DispatchResult::Applied {}
            ),
            "{said}: {result:?}"
        );
        assert!(
            wait_for(|| behind_the_first(&session).starts_with(&["Film".into(), "Second".into()])),
            "{said}: {:?}",
            titles(&session)
        );
        report_loaded(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 2 + count, "{said}");
        session.dispatch(&Command::Close {});
        assert_eq!(titles(&session), ["Film", "Second"], "{said}");
        assert!(waits(&session), "{said}");
    }
}

/// The next file is opened in the private session, and one more after it.
#[test]
fn films_follow_nothing_of_the_private_session_and_what_comes_after_it() {
    for told in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        player.opens_a_file(&session, &engine);
        player.adds(&session, SECOND);
        if told {
            begins(&player, &session);
        } else {
            session.dispatch(&private(true));
        }
        player.opens_a_file(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 1, "told: {told}");
        if told {
            ends(&player, &session);
        } else {
            session.dispatch(&private(false));
        }
        assert_eq!(playlist(&session).items.len(), 1, "told: {told}");
        player.opens_a_file(&session, &engine);
        assert!(wait_for(|| behind_the_first(&session) == ["Second"]));
    }
}

/// A film is added while the file still plays. It comes first, and none of them twice.
#[test]
fn films_added_after_a_private_session_join_the_ones_from_before() {
    let added = [(FILM, ["Film", "Second"].as_slice()), (SECOND, &["Second"])];
    for ((film, all), told) in added.into_iter().flat_map(|it| [(it, false), (it, true)]) {
        for end in ["close", "open", "quit"] {
            let said = format!("{all:?}, told: {told}, {end}");
            let (player, session, engine) = plays_through(told, false);
            player.adds(&session, film);
            match end {
                "close" => {
                    session.dispatch(&Command::Close {});
                    assert!(waits(&session), "{said}");
                    assert!(wait_for(|| titles(&session) == all), "{said}");
                }
                "open" => {
                    player.opens_a_file(&session, &engine);
                    let shown = wait_for(|| behind_the_first(&session) == all);
                    assert!(shown, "{said}: {:?}", titles(&session));
                }
                _ => {
                    quits(session);
                    let (session, _) = player.starts(true);
                    assert!(wait_for(|| titles(&session) == all), "{said}");
                    assert!(waits(&session), "{said}");
                }
            }
        }
    }
}

/// Nothing waited before the private session. The file of that session plays on after it, which no quit
/// writes down, and a film is added behind it. The film is kept, and nothing of the private session.
#[test]
fn a_film_behind_a_file_of_a_private_session_is_kept_over_a_quit() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    begins(&player, &session);
    player.opens_a_file(&session, &engine);
    ends(&player, &session);
    player.adds(&session, FILM);
    assert_eq!(behind_the_first(&session), ["Film"]);
    quits(session);
    let root = player.root.path();
    let written = fs::read_to_string(video_document(root)).unwrap();
    assert!(!written.contains("current.wav") && !shared(root).exists());
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Film"]));
    assert!(waits(&session) && !opened(&engine));
}

/// What was to be opened is a folder without media, or does not load. No film is lost by that.
#[test]
fn an_open_that_fails_after_a_private_session_loses_no_film() {
    for quits_then in [false, true] {
        let (player, session, _) = plays_through(true, true);
        let empty = player.root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        act(
            &session,
            PlaylistAction::Open {
                sources: sources(&[empty]),
                subtitles: Vec::new(),
            },
        );
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
        if quits_then {
            quits(session);
            let (session, _) = player.starts(true);
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        } else {
            session.dispatch(&Command::Close {});
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        }

        let (player, session, engine) = plays_through(true, true);
        let next = player.root.path().join("next").join("next.wav");
        fs::create_dir(next.parent().unwrap()).unwrap();
        fs::write(&next, b"media").unwrap();
        session.dispatch(&Command::Open {
            source: MediaSource::local(&next),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        });
        engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        assert!(wait_for(|| behind_the_first(&session) == ["Film", "Second"]));
        session.dispatch(&Command::Close {});
        assert_eq!(titles(&session), ["Film", "Second"]);
    }
}

/// The viewer goes to another row of the queue that plays on. That one is still from before.
#[test]
fn a_step_in_the_queue_that_plays_on_leaves_the_films_waiting() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    let files = ["a.wav", "b.wav"].map(|name| player.root.path().join(name));
    files.iter().for_each(|it| fs::write(it, b"media").unwrap());
    act(
        &session,
        PlaylistAction::OpenSaved {
            sources: sources(&files),
            index: 0,
            youtube_titles: Vec::new(),
        },
    );
    report_loaded(&session, &engine);
    player.adds(&session, FILM);
    begins(&player, &session);
    ends(&player, &session);
    act(&session, PlaylistAction::Next {});
    report_loaded(&session, &engine);
    assert_eq!(playlist(&session).items.len(), 2);
    session.dispatch(&Command::Close {});
    assert!(wait_for(|| titles(&session) == ["Film"]));
    assert!(waits(&session));
}

/// A YouTube page waited before the private session. It stays in front as it was, and a film that is
/// added after that session stands behind it.
#[test]
fn a_page_that_waited_before_a_private_session_stays_in_front() {
    let player = Player {
        root: closed_in_a_video(),
        library: Arc::new(Mutex::new(Library::new())),
    };
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| playlist(&session).items.len() == 5));
    let before = playlist(&session);
    session.dispatch(&private(true));
    player.opens_a_file(&session, &engine);
    session.dispatch(&private(false));
    player.adds(&session, FILM);
    session.dispatch(&Command::Close {});
    assert!(wait_for(|| playlist(&session).items.len() == 6));
    let after = playlist(&session);
    assert_eq!(after.current_index, before.current_index);
    assert_eq!(after.waiting_at, before.waiting_at);
    assert_eq!(after.items[before.current_index.unwrap() + 1].title, "Film");
}
