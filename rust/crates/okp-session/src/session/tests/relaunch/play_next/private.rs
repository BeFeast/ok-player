//! #1827: a private session begins while something plays, and films of Play Next wait behind it. What
//! plays may close with the library. The films come back when the private session is over.
use super::*;
use crate::playlist::LibraryChange;

pub(super) fn act(session: &Session, action: PlaylistAction) -> DispatchResult {
    session.dispatch(&Command::Playlist { action })
}

pub(super) fn waits(session: &Session) -> bool {
    playlist(session).waiting_at.is_some()
}

/// As the shell does it: the session first, and then the library, which has nothing of before there.
pub(super) fn begins(player: &Player, session: &Session) {
    session.dispatch(&private(true));
    let change = LibraryChange::PrivateSession;
    act(session, PlaylistAction::LibraryChanged { change });
    player.library.lock().unwrap().policy(true);
}

pub(super) fn ends(player: &Player, session: &Session) {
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

/// The Mac closes the current video on each switch, before the next user command.
fn mac_private(player: &Player, session: &Session, enabled: bool) {
    lock(&session.shared.state)
        .relaunch
        .closes_on_private_switch = true;
    session.dispatch(&private(enabled));
    if session.snapshot().source.is_some() && (enabled || playlist(session).guest) {
        session.dispatch(&Command::Close {});
    }
    if enabled {
        act(
            session,
            PlaylistAction::LibraryChanged {
                change: LibraryChange::PrivateSession,
            },
        );
    }
    player.library.lock().unwrap().policy(enabled);
}

fn assert_back(session: &Session, engine: &FakeState, rows: &[String], index: usize) {
    assert!(
        wait_for(|| titles(session) == rows),
        "{:?}",
        titles(session)
    );
    let queue = playlist(session);
    assert_eq!(queue.current_index, Some(index));
    assert!(!queue.guest);
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    assert_eq!(
        session.snapshot().source.as_ref(),
        Some(&queue.items[index].source)
    );
    let last = engine
        .forwarded()
        .into_iter()
        .rev()
        .find(|cmd| matches!(cmd, Command::Open { .. }));
    assert!(
        matches!(
            last,
            Some(Command::Open {
                resume_from: Some(77.0),
                ..
            })
        ),
        "{last:?}"
    );
    report_loaded(session, engine);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
}

#[test]
fn films_behind_a_film_that_closes_come_back_after_a_private_session() {
    for quits_in_it in [false, true] {
        let player = Player::new();
        let (session, engine) = plays_a_film(&player);
        let rows = titles(&session);
        assert_eq!(rows, ["Film", "Second"]);
        mac_private(&player, &session, true);
        assert!(session.snapshot().source.is_none());
        assert!(playlist(&session).items.is_empty());
        player.opens_a_file(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 1);
        if !quits_in_it {
            mac_private(&player, &session, false);
            assert_back(&session, &engine, &rows, 0);
        }
        quits(session);
        player.library.lock().unwrap().policy(false);
        let (session, engine) = player.starts(true);
        assert_back(&session, &engine, &rows, 0);
    }
}

fn opens(engine: &FakeState) -> usize {
    let commands = engine.forwarded();
    let opens = commands
        .iter()
        .filter(|it| matches!(it, Command::Open { .. }));
    opens.count()
}

/// What a viewer does to start the film at `index` of the queue that waits, or to pass it.
fn plays(session: &Session, index: usize) -> Vec<Command> {
    let row = playlist(session).items[index].source.clone();
    vec![
        Command::TogglePause {},
        Command::SetPaused { paused: false },
        Command::Playlist {
            action: PlaylistAction::Jump { index },
        },
        Command::Open {
            source: row.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        },
        Command::History {
            action: HistoryAction::Open {
                source: row,
                resume_from: None,
            },
        },
        Command::Playlist {
            action: PlaylistAction::Next {},
        },
    ]
}

/// #1890: the server says nothing when the private session ends. The film waits for it, and Play, which
/// comes first, opens nothing: not the place nor the queue may go with an open that has to fail.
#[test]
fn play_before_the_server_answers_keeps_the_film_at_its_place() {
    for quit in [false, true] {
        for command in 0..6 {
            let said = format!("quit: {quit}, command {command}");
            let player = Player::new();
            let (session, engine) = plays_a_film(&player);
            let rows = titles(&session);
            mac_private(&player, &session, true);
            session.dispatch(&private(false));
            player.library.lock().unwrap().fails(503);
            assert!(
                wait_for(|| playlist(&session).waiting_at == Some(77)),
                "{said}"
            );
            let before = opens(&engine);
            let command = plays(&session, 0).swap_remove(command);
            let result = session.dispatch(&command);
            thread::sleep(Duration::from_millis(50));
            assert_eq!(opens(&engine), before, "{said}: {result:?}");
            assert_eq!(result, DispatchResult::NoOp {}, "{said}");
            assert_eq!(playlist(&session).waiting_at, Some(77), "{said}");
            assert_eq!(playlist(&session).items.len(), 2, "{said}");
            if quit {
                quits(session);
                let text = fs::read_to_string(shared(player.root.path())).unwrap();
                let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(saved["position"], 77.0, "{said}");
                player.library.lock().unwrap().fails(0);
                let (session, engine) = player.starts(true);
                assert_back(&session, &engine, &rows, 0);
            } else {
                // Next was not for this film, so it comes back as it would have without a press.
                let asked = !matches!(
                    command,
                    Command::Playlist {
                        action: PlaylistAction::Next {}
                    }
                );
                assert_eq!(playlist(&session).play_asked, asked, "{said}");
                player.library.lock().unwrap().fails(0);
                if asked {
                    assert_plays(&session, &engine, &rows, &said);
                } else {
                    assert_back(&session, &engine, &rows, 0);
                }
            }
        }
    }
}

/// The film in front opens at its place and plays. Nobody has pressed anything since.
fn assert_plays(session: &Session, engine: &FakeState, rows: &[String], said: &str) {
    assert!(
        wait_for(|| session.snapshot().status == Status::Opening),
        "{said}"
    );
    let queue = playlist(session);
    assert_eq!(titles(session), rows, "{said}");
    assert!(!queue.play_asked, "{said}");
    assert_eq!(queue.waiting_at, None, "{said}");
    let commands = engine.forwarded();
    let last = commands.iter().rev().find_map(|command| match command {
        Command::Open { resume_from, .. } => Some(*resume_from),
        _ => None,
    });
    assert_eq!(last, Some(Some(77.0)), "{said}");
    report_loaded(session, engine);
    assert!(
        wait_for(|| session.snapshot().status == Status::Playing),
        "{said}: {:?}",
        session.snapshot().status
    );
}

/// "Film" waits at 77 s for a server that does not answer.
fn film_that_waits() -> (Player, Session, Arc<FakeState>) {
    let player = Player::new();
    let (session, engine) = plays_a_film(&player);
    mac_private(&player, &session, true);
    session.dispatch(&private(false));
    player.library.lock().unwrap().fails(503);
    assert!(wait_for(|| playlist(&session).waiting_at == Some(77)));
    assert!(!playlist(&session).play_asked);
    (player, session, engine)
}

/// The same, and Play was pressed.
fn asked_to_play() -> (Player, Session, Arc<FakeState>) {
    let (player, session, engine) = film_that_waits();
    session.drain_events();
    session.dispatch(&Command::TogglePause {});
    assert!(playlist(&session).play_asked);
    (player, session, engine)
}

/// #1913: Home shows that the press was heard, so the shell has to be told without asking.
#[test]
fn the_shell_is_told_that_play_was_asked_for_and_when_that_is_over() {
    let (_player, session, _) = asked_to_play();
    let told = |asked: bool| {
        session.drain_events().iter().any(|event| {
            matches!(event, Event::PlaylistChanged { playlist }
                if playlist.play_asked == asked && playlist.waiting_at == Some(77))
        })
    };
    assert!(wait_for(|| told(true)));
    lock(&session.shared.state)
        .relaunch
        .play_was_asked_long_ago();
    session.shared.signal.notify();
    assert!(wait_for(|| told(false)));
}

/// #1913: the film does not start by itself once the viewer has turned to something else, or long after.
#[test]
fn a_press_of_play_is_forgotten_when_the_viewer_does_something_else_and_after_a_while() {
    for what in ["paused", "late"] {
        let (player, session, engine) = asked_to_play();
        match what {
            "paused" => {
                session.dispatch(&Command::SetPaused { paused: true });
            }
            _ => {
                lock(&session.shared.state)
                    .relaunch
                    .play_was_asked_long_ago();
                session.shared.signal.notify();
            }
        }
        assert!(wait_for(|| !playlist(&session).play_asked), "{what}");
        player.library.lock().unwrap().fails(0);
        assert!(
            wait_for(|| session.snapshot().status == Status::Opening),
            "{what}"
        );
        report_loaded(&session, &engine);
        assert!(
            wait_for(|| session.snapshot().status == Status::Paused),
            "{what}"
        );
    }
}

/// #1913: a close takes the film out of the way with or without a press of Play before it.
#[test]
fn a_close_after_a_press_of_play_leaves_nothing_that_opens_by_itself() {
    for asked in [false, true] {
        let (player, session, engine) = film_that_waits();
        if asked {
            session.dispatch(&Command::TogglePause {});
        }
        assert_eq!(playlist(&session).play_asked, asked);
        let before = opens(&engine);
        session.dispatch(&Command::Close {});
        player.library.lock().unwrap().fails(0);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens(&engine), before, "asked: {asked}");
        assert!(!playlist(&session).play_asked, "asked: {asked}");
    }
}

/// #1913: a file that was opened since plays on when the server is back.
#[test]
fn a_press_of_play_does_not_take_the_place_of_what_was_opened_since() {
    let (player, session, engine) = asked_to_play();
    player.opens_a_file(&session, &engine);
    let before = opens(&engine);
    let open = session.snapshot().source;
    player.library.lock().unwrap().fails(0);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(session.snapshot().source, open);
    assert_eq!(opens(&engine), before);
    assert!(!playlist(&session).play_asked);
}

/// #1913: nor does it bring back a film after a sign-out, or into a private session.
#[test]
fn a_press_of_play_ends_with_a_sign_out_and_with_a_private_session() {
    for signs_out in [false, true] {
        let (player, session, engine) = asked_to_play();
        let before = opens(&engine);
        if signs_out {
            let change = LibraryChange::SignedOut;
            act(&session, PlaylistAction::LibraryChanged { change });
            player.library.lock().unwrap().signs_out();
        } else {
            mac_private(&player, &session, true);
        }
        player.library.lock().unwrap().fails(0);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens(&engine), before, "signs out: {signs_out}");
        assert!(!playlist(&session).play_asked, "signs out: {signs_out}");
    }
}

/// The same after an ordinary quit: the next start does not reach the server. With a file in the queue
/// Up Next shows the rows meanwhile.
#[test]
fn play_after_a_start_without_the_server_keeps_the_film_at_its_place() {
    for with_a_file in [false, true] {
        for quit in [false, true] {
            let said = format!("file: {with_a_file}, quit: {quit}");
            let player = Player::new();
            let (session, engine) = player.starts(true);
            if with_a_file {
                player.opens_a_file(&session, &engine);
            }
            player.adds(&session, SECOND);
            player.adds(&session, FILM);
            let index = usize::from(with_a_file);
            session.dispatch(&plays(&session, index).swap_remove(2));
            report_loaded(&session, &engine);
            let rows = titles(&session);
            assert_eq!(rows[index], "Film", "{said}");
            quits(session);

            player.library.lock().unwrap().fails(503);
            let (session, engine) = player.starts(true);
            assert!(
                wait_for(|| lock(&session.shared.state).relaunch.holding()),
                "{said}"
            );
            thread::sleep(Duration::from_millis(100));
            let shown = playlist(&session).items.len();
            assert_eq!(shown, if with_a_file { 3 } else { 0 }, "{said}");
            let mut commands = vec![Command::TogglePause {}];
            if with_a_file {
                // Next skips the waiting Jellyfin rows and wraps to the local file.
                assert_eq!(playlist(&session).next_index, Some(0), "{said}");
                commands = plays(&session, index);
                commands.retain(|it| {
                    matches!(
                        it,
                        Command::TogglePause {}
                            | Command::SetPaused { .. }
                            | Command::Playlist {
                                action: PlaylistAction::Jump { .. }
                            }
                    )
                });
                assert_eq!(commands.len(), 3);
            }
            for command in commands {
                let result = session.dispatch(&command);
                thread::sleep(Duration::from_millis(20));
                assert_eq!(opens(&engine), 0, "{said}: {command:?} {result:?}");
            }
            if quit {
                quits(session);
                player.library.lock().unwrap().fails(0);
                let (session, engine) = player.starts(true);
                assert_back(&session, &engine, &rows, index);
            } else {
                // As the shell does it once the sign-in is back.
                player.library.lock().unwrap().fails(0);
                player.signs_in(&session);
                if !with_a_file {
                    assert_back(&session, &engine, &rows, index);
                    continue;
                }
                // The rows that were shown get their addresses, and a click opens the film as any row.
                let ready = || {
                    let row = playlist(&session).items[index].source.location.clone();
                    !okp_core::jellyfin::is_resume_placeholder(&row)
                };
                assert!(wait_for(ready), "{said}");
                assert_eq!(playlist(&session).current_index, Some(index), "{said}");
                let result = session.dispatch(&plays(&session, index).swap_remove(2));
                assert!(
                    matches!(result, DispatchResult::Accepted { .. }),
                    "{said}: {result:?}"
                );
            }
        }
    }
}

/// #1957: a film that played before an update goes on by itself also when its server answers only later,
/// once the engine shows it. Without the press it comes back paused.
#[test]
fn a_film_goes_on_after_an_update_when_its_server_answers_later() {
    for pressed in [false, true] {
        let player = Player::new();
        let (session, engine) = plays_a_film(&player);
        quits(session);
        player.library.lock().unwrap().fails(503);
        drop(engine);
        let (session, engine) = player.starts_without_a_queue(true);
        if pressed {
            assert_eq!(session.dispatch(&press(5)), DispatchResult::Applied {});
        }
        session.dispatch(&Command::RestoreQueue {});
        thread::sleep(Duration::from_millis(200));
        assert_eq!(opens(&engine), 0, "pressed: {pressed}");
        player.library.lock().unwrap().fails(0);
        player.signs_in(&session);
        assert!(
            wait_for(|| session.snapshot().status == Status::Opening),
            "pressed: {pressed}"
        );
        report_loaded(&session, &engine);
        engine.publish(|_| {}, vec![MpvEvent::PlaybackRestart { path: None }]);
        let goes = || {
            let commands = engine.forwarded();
            commands.contains(&Command::SetPaused { paused: false })
        };
        if pressed {
            assert!(wait_for(goes));
        } else {
            thread::sleep(Duration::from_millis(200));
            assert!(!goes());
        }
        assert_eq!(opens(&engine), 1, "pressed: {pressed}");
    }
}

#[test]
fn private_switches_keep_the_middle_file_and_every_row_in_order() {
    for mixed in [false, true] {
        for quit in [false, true] {
            let player = Player::new();
            let (session, engine) = player.starts(true);
            let files = fixture(player.root.path());
            open_queue(&session, &engine, &files);
            if mixed {
                player.adds(&session, SECOND);
            }
            let rows = titles(&session);
            for round in 0..2 {
                mac_private(&player, &session, true);
                assert!(playlist(&session).items.is_empty());
                assert!(!waits(&session));
                if quit || round == 1 {
                    player.opens_a_file(&session, &engine);
                    player.adds(&session, FILM);
                    assert_eq!(playlist(&session).items.len(), 2);
                    engine.publish(|state| state.playback.time_pos = Some(23.0), vec![]);
                    assert!(wait_for(|| session.snapshot().time_pos == Some(23.0)));
                    if quit {
                        break;
                    }
                }
                mac_private(&player, &session, false);
                assert_back(&session, &engine, &rows, files.index);
            }
            quits(session);
            player.library.lock().unwrap().policy(false);
            let (session, engine) = player.starts(true);
            assert_back(&session, &engine, &rows, files.index);
        }
    }
}

#[test]
fn a_crash_in_private_keeps_only_the_public_queue() {
    for film in [false, true] {
        let player = Player::new();
        let (session, engine, index) = if film {
            let (session, engine) = plays_a_film(&player);
            (session, engine, 0)
        } else {
            let (session, engine) = player.starts(true);
            let files = fixture(player.root.path());
            open_queue(&session, &engine, &files);
            player.adds(&session, SECOND);
            (session, engine, files.index)
        };
        let rows = titles(&session);
        mac_private(&player, &session, true);
        let saved = fs::read(shared(player.root.path())).expect("checkpoint at entry");
        player.opens_a_file(&session, &engine);
        player.adds(&session, FILM);
        drop(session); // no CloseForQuit
        assert_eq!(fs::read(shared(player.root.path())).unwrap(), saved);
        player.library.lock().unwrap().policy(false);
        let (session, engine) = player.starts(true);
        assert_back(&session, &engine, &rows, index);
    }
}

#[test]
fn private_recovery_respects_resume_and_leaves_no_stale_queue_on_return() {
    for enabled in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        session.dispatch(&resume(enabled));
        let files = fixture(player.root.path());
        open_queue(&session, &engine, &files);
        let rows = titles(&session);
        mac_private(&player, &session, true);
        assert_eq!(shared(player.root.path()).exists(), enabled);
        mac_private(&player, &session, false);
        assert_back(&session, &engine, &rows, files.index);
        assert!(!shared(player.root.path()).exists());
    }
}

#[test]
fn a_crash_in_private_does_not_start_a_film_that_only_waited() {
    let player = Player::new();
    let (session, _) = player.starts(true);
    player.adds(&session, SECOND);
    mac_private(&player, &session, true);
    drop(session);
    player.library.lock().unwrap().policy(false);
    let (session, engine) = player.starts(true);
    assert!(wait_for(|| titles(&session) == ["Second"]));
    assert!(waits(&session));
    assert!(!opened(&engine));
}

#[test]
fn a_queue_that_only_waited_stays_hidden_then_waits_again() {
    let player = Player::new();
    let (session, engine) = player.starts(true);
    player.adds(&session, SECOND);
    player.adds(&session, FILM);
    for _ in 0..2 {
        mac_private(&player, &session, true);
        assert!(playlist(&session).items.is_empty());
        assert!(!waits(&session));
        mac_private(&player, &session, false);
        assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
        assert!(waits(&session));
        assert!(!opened(&engine));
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
    mac_private(&player, &session, true);
    assert!(playlist(&session).items.is_empty());
    mac_private(&player, &session, false);
    assert_back(&session, &engine, &["Film".into(), "Second".into()], 0);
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

/// The private session begins with nothing open. A film is added there, and then a file is opened, in
/// each way there is. The file plays on after that session, and nothing of it is written down.
#[test]
fn a_file_of_a_private_session_stays_one_when_the_films_of_it_leave() {
    for (kind, told) in (0..3).flat_map(|it| [(it, false), (it, true)]) {
        let said = format!("kind {kind}, told: {told}");
        let player = Player::new();
        let (session, engine) = player.starts(true);
        switches(&player, &session, true, told);
        player.adds(&session, FILM);
        let folder = player.root.path().join("private");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("secret.wav");
        fs::write(&file, b"media").unwrap();
        let command = match kind {
            0 => Command::Open {
                source: MediaSource::local(&file),
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            },
            1 => Command::Playlist {
                action: PlaylistAction::Open {
                    sources: sources(&[file]),
                    subtitles: Vec::new(),
                },
            },
            _ => Command::Playlist {
                action: PlaylistAction::OpenSaved {
                    sources: sources(&[file]),
                    index: 0,
                    youtube_titles: Vec::new(),
                },
            },
        };
        session.dispatch(&command);
        report_loaded(&session, &engine);
        assert_eq!(behind_the_first(&session), ["Film"], "{said}");
        switches(&player, &session, false, told);
        assert!(session.snapshot().source.is_some(), "{said}");
        assert_eq!(playlist(&session).items.len(), 1, "{said}");
        assert!(
            lock(&session.shared.state).playlist.is_guest(),
            "{said}: the file is still one of the private session"
        );

        player.adds(&session, SECOND);
        assert_eq!(behind_the_first(&session), ["Second"], "{said}");
        quits(session);
        for entry in fs::read_dir(player.root.path()).unwrap().flatten() {
            if entry.path().is_file() && entry.file_name() != "secret.wav" {
                let written = fs::read(entry.path()).unwrap();
                let written = String::from_utf8_lossy(&written);
                assert!(!written.contains("secret"), "{said}: {entry:?}");
            }
        }
        let (session, _) = player.starts(true);
        assert!(wait_for(|| titles(&session) == ["Second"]), "{said}");
    }
}

/// The private session on or off. `told`: the library hears of it, as on a Mac.
pub(super) fn switches(player: &Player, session: &Session, on: bool, told: bool) {
    match (on, told) {
        (true, true) => begins(player, session),
        (false, true) => ends(player, session),
        _ => {
            session.dispatch(&private(on));
        }
    }
}

/// A film is added between two private sessions, while the same file plays. The second one puts it aside
/// as well. `before`: another film waits from before the first one.
#[test]
fn a_film_added_between_two_private_sessions_is_not_lost() {
    for (told, before) in [(false, false), (false, true), (true, false), (true, true)] {
        for end in ["close in it", "quit in it", "close", "quit", "open"] {
            let said = format!("told: {told}, before: {before}, {end}");
            let all: &[&str] = if before {
                &["Film", "Second"]
            } else {
                &["Film"]
            };
            let player = Player::new();
            let (session, engine) = player.starts(true);
            player.opens_a_file(&session, &engine);
            if before {
                player.adds(&session, SECOND);
            }
            switches(&player, &session, true, told);
            if !before {
                player.opens_a_file(&session, &engine);
            }
            switches(&player, &session, false, told);
            player.adds(&session, FILM);
            assert_eq!(behind_the_first(&session), ["Film"], "{said}");
            switches(&player, &session, true, told);
            // Nothing of them is seen there.
            assert_eq!(playlist(&session).items.len(), 1, "{said}");
            if end == "close in it" {
                session.dispatch(&Command::Close {});
                assert!(!titles(&session).concat().contains("Film"), "{said}");
            }
            if end != "quit in it" {
                switches(&player, &session, false, told);
            }
            if end == "open" {
                player.opens_a_file(&session, &engine);
                let shown = wait_for(|| behind_the_first(&session) == all);
                assert!(shown, "{said}: {:?}", titles(&session));
                continue;
            }
            if end == "close" {
                session.dispatch(&Command::Close {});
            }
            let session = if end.starts_with("quit") {
                quits(session);
                player.library.lock().unwrap().policy(false);
                player.starts(true).0
            } else {
                session
            };
            let shown = wait_for(|| titles(&session) == all);
            assert!(shown, "{said}: {:?}", titles(&session));
            assert!(waits(&session), "{said}");
        }
    }
}

/// A film that was put aside is added again, and plays. No copy of it waits after that.
#[test]
fn a_film_that_is_added_again_and_plays_leaves_no_copy() {
    for (told, both) in [(false, false), (true, false), (true, true)] {
        for end in ["close", "open", "quit"] {
            let said = format!("told: {told}, both: {both}, {end}");
            let rest: &[&str] = if both { &["Film"] } else { &[] };
            let (player, session, engine) = plays_through(told, both);
            player.adds(&session, SECOND);
            act(&session, PlaylistAction::Next {});
            report_loaded(&session, &engine);
            if end == "open" {
                player.opens_a_file(&session, &engine);
                let shown = wait_for(|| behind_the_first(&session) == rest);
                assert!(shown, "{said}: {:?}", titles(&session));
                continue;
            }
            session.dispatch(&Command::Close {});
            assert!(wait_for(|| titles(&session) == rest), "{said}");
            if end == "quit" {
                quits(session);
                let (session, _) = player.starts(true);
                assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
                assert!(wait_for(|| titles(&session) == rest), "{said}");
            }
        }
    }
}

/// What was to be opened is refused at once. The films have their titles back when the file is closed.
#[test]
fn a_refused_open_after_a_private_session_leaves_no_film_without_a_title() {
    for kind in ["text", "nothing", "title"] {
        let (player, session, _) = plays_through(true, true);
        // The end of the private session asks for the rows by itself, and that is over.
        assert!(wait_for(|| lock(&session.shared.state).relaunch.settled()));
        let text = player.root.path().join("notes.txt");
        fs::write(&text, b"x").unwrap();
        let saved = |sources| PlaylistAction::OpenSaved {
            sources,
            index: 0,
            youtube_titles: Vec::new(),
        };
        let action = match kind {
            "text" => saved(sources(&[text])),
            "nothing" => saved(Vec::new()),
            _ => PlaylistAction::OpenTitle {
                source: MediaSource::url(""),
                resume_from: None,
            },
        };
        let result = act(&session, action);
        assert!(
            matches!(
                result,
                DispatchResult::Rejected { .. } | DispatchResult::NoOp {}
            ),
            "{kind}: {result:?}"
        );
        session.dispatch(&Command::Close {});
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "{kind}"
        );
        assert!(waits(&session));
    }
}

/// The films are put aside, the file plays on, and the viewer signs out or changes what the library shows.
#[test]
fn films_put_aside_go_with_a_sign_out_and_stay_with_a_new_policy() {
    for change in [LibraryChange::SignedOut, LibraryChange::Policy] {
        let left = change == LibraryChange::SignedOut;
        let (player, session, _) = plays_through(true, true);
        act(&session, PlaylistAction::LibraryChanged { change });
        if left {
            player.library.lock().unwrap().signs_out();
        } else {
            player.library.lock().unwrap().policy(false);
        }
        assert!(session.snapshot().source.is_some());
        session.dispatch(&Command::Close {});
        if left {
            thread::sleep(Duration::from_millis(100));
            assert!(playlist(&session).items.is_empty());
            quits(session);
            assert!(!video_document(player.root.path()).exists());
        } else {
            assert!(wait_for(|| titles(&session) == ["Film", "Second"]));
            assert!(waits(&session));
        }
    }
}

/// A film waits from before, and another one is added behind a file of the private session. Only the one
/// from before comes back, also when the library has not heard of that session.
#[test]
fn a_film_of_a_private_session_does_not_join_the_ones_from_before() {
    for (told, closes) in [(false, false), (false, true), (true, false), (true, true)] {
        let said = format!("told: {told}, closes: {closes}");
        let player = Player::new();
        let (session, engine) = player.starts(true);
        player.opens_a_file(&session, &engine);
        player.adds(&session, SECOND);
        switches(&player, &session, true, told);
        player.opens_a_file(&session, &engine);
        player.adds(&session, FILM);
        assert_eq!(behind_the_first(&session), ["Film"], "{said}");
        if closes {
            session.dispatch(&Command::Close {});
        }
        switches(&player, &session, false, told);
        session.dispatch(&Command::Close {});
        assert!(wait_for(|| titles(&session) == ["Second"]), "{said}");
        quits(session);
        let (session, _) = player.starts(true);
        assert!(wait_for(|| titles(&session) == ["Second"]), "{said}");
    }
}

/// The film of a private session is still being opened when that ends, or it did not load. It is one of
/// that session all the same. `before`: another film waits from before it.
#[test]
fn a_film_of_a_private_session_that_did_not_come_to_play_is_not_kept() {
    for (told, before, fails) in [
        (false, false, false),
        (false, false, true),
        (false, true, false),
        (false, true, true),
        (true, true, false),
        (true, true, true),
    ] {
        for end in ["quit", "close", "open"] {
            let said = format!("told: {told}, before: {before}, fails: {fails}, {end}");
            let all: &[&str] = if before { &["Second"] } else { &[] };
            let player = Player::new();
            let (session, engine) = player.starts(true);
            if before {
                player.adds(&session, SECOND);
            }
            switches(&player, &session, true, told);
            player.opens_a_file(&session, &engine);
            player.adds(&session, FILM);
            act(&session, PlaylistAction::Next {});
            assert!(wait_for(|| session.snapshot().status == Status::Opening));
            if fails {
                engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
                assert!(wait_for(|| session.snapshot().status == Status::Ended));
            }
            switches(&player, &session, false, told);
            match end {
                "close" => {
                    session.dispatch(&Command::Close {});
                    assert!(wait_for(|| titles(&session) == all), "{said}");
                }
                "open" => {
                    player.opens_a_file(&session, &engine);
                    let shown = wait_for(|| behind_the_first(&session) == all);
                    assert!(shown, "{said}: {:?}", titles(&session));
                    session.dispatch(&Command::Close {});
                }
                _ => {}
            }
            quits(session);
            let root = player.root.path();
            for entry in fs::read_dir(root).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("queue-resume") {
                    let written = fs::read_to_string(entry.path()).unwrap();
                    let item = uuid::Uuid::parse_str(FILM).unwrap().to_string();
                    assert!(!written.contains(&item), "{said}: {name}");
                }
            }
            let (session, _) = player.starts(true);
            assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
            assert!(wait_for(|| titles(&session) == all), "{said}");
        }
    }
}

/// The saved queue stands at a film that is hidden, so this launch does not show it and it stays on the
/// disk. A film that is added twice around a private session takes nothing of it away.
#[test]
fn a_film_that_is_added_again_leaves_the_saved_queue_that_was_not_shown() {
    for told in [false, true] {
        let player = Player::new();
        let (session, engine) = player.starts(true);
        player.adds(&session, FILM);
        session.dispatch(&Command::TogglePause {});
        report_loaded(&session, &engine);
        quits(session);
        let root = player.root.path();
        assert!(shared(root).exists());

        player.library.lock().unwrap().hides(FILM);
        let (session, engine) = player.starts(true);
        assert!(wait_for(|| lock(&session.shared.state).relaunch.holding()));
        assert!(wait_for(|| shared(root).exists()));
        player.adds(&session, SECOND);
        switches(&player, &session, true, told);
        player.opens_a_file(&session, &engine);
        switches(&player, &session, false, told);
        player.adds(&session, SECOND);
        assert!(shared(root).exists(), "told: {told}");
        quits(session);
        assert!(shared(root).exists(), "told: {told}");

        player.library.lock().unwrap().hides("");
        let (session, _) = player.starts(true);
        assert!(
            wait_for(|| titles(&session) == ["Film", "Second"]),
            "told: {told}"
        );
    }
}
