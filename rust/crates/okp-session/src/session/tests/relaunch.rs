use super::*;
use crate::protocol::{PlaylistState, RepeatMode};
use crate::session::relaunch::QUIT_SAVE_TIMEOUT;
use okp_core::play_on;
use okp_core::queue_resume::{self, ResumeQueue};
use std::fs;

fn session_at(root: &Path) -> (Session, Arc<FakeState>) {
    let engine = Arc::new(FakeState::default());
    let session = Session::start(
        Box::new(FakeEngine(Arc::clone(&engine))),
        SessionHistory::open(&root.join("data")),
        Some(SettingsStore::open_at(root.join("settings.json"))),
    );
    let answer = session.set_quit_answer_timeout(WAIT_LIMIT);
    assert_eq!(answer, QUIT_SAVE_TIMEOUT / 2);
    // These tests check what a quit saves, not how fast the disk syncs it. They
    // lift the bound, so make sure that an application session starts with it.
    let bound = session.set_quit_save_timeout(WAIT_LIMIT);
    assert_eq!(bound, QUIT_SAVE_TIMEOUT);
    (session, engine)
}

fn fixture(root: &Path) -> ResumeQueue {
    let paths: Vec<_> = (0..6)
        .map(|i| root.join(format!("track-{i}.wav")))
        .collect();
    for path in &paths {
        fs::write(path, b"media").unwrap();
    }
    ResumeQueue {
        entries: paths.into_iter().map(queue_resume::Entry::Local).collect(),
        index: 2,
        position: 77.0,
        playback: None,
    }
}

/// An open of one file adds the others of its folder, whenever they have been read. A test that is
/// about the open alone leaves only that file there.
fn leave_only(queue: &ResumeQueue, index: usize) {
    for (at, entry) in queue.entries.iter().enumerate() {
        if at != index {
            fs::remove_file(entry.local_path().unwrap()).unwrap();
        }
    }
}

fn open_queue(session: &Session, engine: &FakeState, queue: &ResumeQueue) {
    let result = session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenSaved {
            sources: queue
                .entries
                .iter()
                .map(|entry| MediaSource::local(entry.local_path().unwrap()))
                .collect(),
            index: queue.index,
            youtube_titles: Vec::new(),
        },
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    report_loaded(session, engine);
}

fn report_loaded(session: &Session, engine: &FakeState) {
    engine.publish(
        |state| {
            state.playback.time_pos = Some(77.0);
            state.playback.duration = Some(180.0);
        },
        vec![file_loaded()],
    );
    assert!(wait_for(|| matches!(
        session.snapshot().status,
        Status::Paused | Status::Playing
    )));
}

fn playlist(session: &Session) -> PlaylistState {
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("missing playlist")
    };
    playlist
}

fn private(enabled: bool) -> Command {
    Command::History {
        action: HistoryAction::SetPrivate { enabled },
    }
}

fn resume(enabled: bool) -> Command {
    Command::SetPlaybackSettings {
        resume: Some(enabled),
        auto_advance: None,
        repeat: None,
        shuffle: None,
        gapless: None,
        default_volume: None,
    }
}

#[test]
fn relaunch_restores_runtime_modes_and_the_actual_shuffled_next_row() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    for action in [
        PlaylistAction::SetShuffle {
            enabled: true,
            seed: Some(17),
        },
        PlaylistAction::SetRepeat {
            mode: RepeatMode::All,
        },
        PlaylistAction::SetAutoAdvance { enabled: false },
    ] {
        assert_eq!(
            session.dispatch(&Command::Playlist { action }),
            DispatchResult::Applied {}
        );
    }
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    });
    report_loaded(&session, &engine);
    let before = playlist(&session);
    let next = lock(&session.shared.state)
        .playlist
        .list()
        .peek_wrapping_index(1);
    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
        DispatchResult::Accepted { .. }
    ));
    drop(session);
    let (session, engine) = session_at(dir.path());
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(playlist(&session), before);
    assert!(!lock(&session.shared.state).playlist.list().auto_advance());
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    });
    assert_eq!(playlist(&session).current_index, next);
}

fn press(seconds_ago: u64) -> Command {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    Command::PlayOn {
        pressed: (now.as_secs() - seconds_ago).to_string(),
    }
}

/// The engine has loaded the film and shows its first picture.
fn loaded_and_shown() -> Vec<MpvEvent> {
    vec![file_loaded(), MpvEvent::PlaybackRestart { path: None }]
}

/// The film comes back at `at`, after `first` and whatever `meanwhile` does, and plays or not.
fn comes_back(first: &[Command], meanwhile: &[Command], at: f64) -> Status {
    let dir = tempfile::tempdir().unwrap();
    queue_resume::save(dir.path(), &fixture(dir.path())).unwrap();
    play_on::leave_mark(dir.path()).unwrap();
    let (session, engine) = session_at(dir.path());
    for command in first {
        session.dispatch(command);
    }
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    for command in meanwhile {
        session.dispatch(command);
    }
    engine.publish(
        |state| {
            state.playback.paused = true;
            state.playback.time_pos = Some(at);
            state.playback.duration = Some(180.0);
        },
        loaded_and_shown(),
    );
    assert!(wait_for(|| lock(&session.shared.state)
        .relaunch
        .restoring
        .is_none()));
    let asked = lock(&engine.forwarded)
        .iter()
        .filter(|(command, _)| *command == Command::SetPaused { paused: false })
        .count();
    assert!(asked <= 1);
    assert!(lock(&session.shared.state).relaunch.play_on.is_none());
    if asked == 1 {
        Status::Playing
    } else {
        Status::Paused
    }
}

#[test]
fn a_film_that_played_before_an_update_goes_on_once_at_its_place() {
    assert_eq!(comes_back(&[press(5)], &[], 77.0), Status::Playing);
    // What the shell sets up by itself is not the viewer.
    let links = Command::SetUriSchemeHandling { enabled: true };
    assert_eq!(comes_back(&[press(5), links], &[], 77.0), Status::Playing);
}

/// Loaded, and the engine has not arrived at the place yet: a Play now could leave the film standing.
#[test]
fn a_film_goes_on_only_when_the_engine_shows_its_picture_and_not_after_the_time_is_over() {
    for (pressed, wait, plays) in [(5, 0, true), (59, 2, false)] {
        let dir = tempfile::tempdir().unwrap();
        queue_resume::save(dir.path(), &fixture(dir.path())).unwrap();
        play_on::leave_mark(dir.path()).unwrap();
        let (session, engine) = session_at(dir.path());
        assert_eq!(
            session.dispatch(&press(pressed)),
            DispatchResult::Applied {}
        );
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        let asked = || {
            lock(&engine.forwarded)
                .iter()
                .any(|(command, _)| *command == Command::SetPaused { paused: false })
        };
        engine.publish(
            |state| {
                state.playback.paused = true;
                state.playback.time_pos = Some(77.0);
                state.playback.duration = Some(180.0);
            },
            vec![file_loaded()],
        );
        assert!(wait_for(|| session.snapshot().status == Status::Paused));
        publish_and_settle(&engine, |_| {});
        assert!(!asked(), "before the picture");
        thread::sleep(Duration::from_secs(wait));
        engine.publish(|_| {}, vec![MpvEvent::PlaybackRestart { path: None }]);
        assert!(wait_for(|| lock(&session.shared.state)
            .relaunch
            .restoring
            .is_none()));
        assert_eq!(asked(), plays);
        if !plays {
            assert_eq!(session.snapshot().status, Status::Paused);
        }
    }
}

/// Where the next launch finds a film that has played from 77 to 120 after it came back.
fn place_after_it_played(first: Option<Command>, then: Option<Command>) -> f64 {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    queue_resume::save(dir.path(), &queue).unwrap();
    play_on::leave_mark(dir.path()).unwrap();
    let (session, engine) = session_at(dir.path());
    if let Some(command) = first {
        session.dispatch(&command);
    }
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    let show = |paused: bool, at: f64, events| {
        engine.publish(
            |state| {
                state.playback.paused = paused;
                state.playback.time_pos = Some(at);
                state.playback.duration = Some(180.0);
            },
            events,
        );
    };
    show(true, 77.0, loaded_and_shown());
    assert!(wait_for(|| lock(&session.shared.state)
        .relaunch
        .restoring
        .is_none()));
    if let Some(command) = then {
        session.dispatch(&command);
    }
    show(false, 77.5, Vec::new());
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    show(false, 120.0, Vec::new());
    assert!(wait_for(|| session.snapshot().time_pos == Some(120.0)));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let file = dir
        .path()
        .join("data")
        .join(crate::history::HISTORY_FILE_NAME);
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let film = queue.entries[queue.index].local_path().unwrap();
    saved["files"][film.to_str().unwrap()]["position"]
        .as_f64()
        .unwrap()
}

#[test]
fn a_film_that_goes_on_by_itself_is_followed_like_one_that_the_viewer_starts() {
    let play = Command::SetPaused { paused: false };
    assert_eq!(place_after_it_played(None, Some(play)), 120.0);
    assert_eq!(place_after_it_played(Some(press(5)), None), 120.0);
}

#[test]
fn a_film_stays_paused_without_the_press_or_too_late_or_elsewhere() {
    assert_eq!(comes_back(&[], &[], 77.0), Status::Paused);
    assert_eq!(comes_back(&[press(62)], &[], 77.0), Status::Paused);
    assert_eq!(comes_back(&[press(5)], &[], 0.0), Status::Paused);
    let nonsense = Command::PlayOn {
        pressed: "soon".into(),
    };
    assert_eq!(comes_back(&[nonsense], &[], 77.0), Status::Paused);
}

#[test]
fn anything_the_viewer_does_first_ends_playing_on() {
    for command in [
        Command::SetVolume { volume: 30.0 },
        Command::SetMute { muted: true },
        Command::TogglePause {},
    ] {
        assert_ne!(comes_back(&[press(5)], &[command], 77.0), Status::Playing);
    }
}

/// A film plays, `before_the_end` happens, and this launch ends, by a quit or not. Whether the next
/// ones, each started by an installer, may play it on.
fn next_launches(before_the_end: &[Command], quits: bool) -> [bool; 2] {
    let dir = tempfile::tempdir().unwrap();
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &fixture(dir.path()));
    for command in before_the_end {
        session.dispatch(command);
    }
    if quits {
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
    }
    drop(session);
    [(), ()].map(|()| {
        let (session, _engine) = session_at(dir.path());
        session.dispatch(&press(5)) == DispatchResult::Applied {}
    })
}

#[test]
fn only_an_ordinary_quit_outside_a_private_session_lets_the_next_launch_play_on() {
    assert_eq!(next_launches(&[], true), [true, false]);
    // The queue from before a private session comes back all the same, and stays paused.
    assert_eq!(next_launches(&[private(true)], true), [false, false]);
    assert_eq!(
        next_launches(&[private(true), private(false)], true),
        [true, false]
    );
    // A crash, or an end by force.
    assert_eq!(next_launches(&[], false), [false, false]);
}

#[test]
fn a_mark_that_cannot_be_taken_away_lets_nothing_play_on() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("quit-in-public").join("x")).unwrap();
    for _ in 0..2 {
        let (session, _engine) = session_at(dir.path());
        assert_eq!(session.dispatch(&press(5)), DispatchResult::NoOp {});
    }
}

#[test]
fn a_film_at_its_start_or_near_its_end_stays_paused() {
    // The place is where it was saved; the rule has to be what refuses.
    for at in [0.0, 176.0] {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = fixture(dir.path());
        queue.position = at;
        queue_resume::save(dir.path(), &queue).unwrap();
        play_on::leave_mark(dir.path()).unwrap();
        let (session, engine) = session_at(dir.path());
        assert_eq!(session.dispatch(&press(5)), DispatchResult::Applied {});
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        engine.publish(
            |state| {
                state.playback.paused = true;
                state.playback.time_pos = Some(at);
                state.playback.duration = Some(180.0);
            },
            loaded_and_shown(),
        );
        assert!(wait_for(|| lock(&session.shared.state)
            .relaunch
            .restoring
            .is_none()));
        let asked = lock(&engine.forwarded)
            .iter()
            .any(|(command, _)| *command == Command::SetPaused { paused: false });
        assert!(!asked, "{at}");
    }
}

#[test]
fn nothing_plays_on_after_a_private_session_or_for_a_second_restore() {
    let dir = tempfile::tempdir().unwrap();
    queue_resume::save(dir.path(), &fixture(dir.path())).unwrap();
    play_on::leave_mark(dir.path()).unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&private(true));
    session.dispatch(&press(5));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert!(lock(&engine.forwarded).is_empty());
    drop(session);

    play_on::leave_mark(dir.path()).unwrap();
    let (session, _engine) = session_at(dir.path());
    session.dispatch(&Command::RestoreQueue {});
    assert_eq!(session.dispatch(&press(5)), DispatchResult::NoOp {});
}

#[test]
fn relaunch_private_never_consumes_or_overwrites_a_public_save() {
    let dir = tempfile::tempdir().unwrap();
    let public = fixture(dir.path());
    queue_resume::save(dir.path(), &public).unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&private(true));
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert_eq!(
        session.dispatch(&Command::DiscardQueueResume {}),
        DispatchResult::Applied {}
    );
    let guest = dir.path().join("guest.wav");
    fs::write(&guest, b"media").unwrap();
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenTitle {
            source: MediaSource::local(&guest),
            resume_from: None,
        },
    });
    report_loaded(&session, &engine);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    assert_eq!(queue_resume::take(dir.path()).unwrap(), Some(public));
    assert!(
        !dir.path()
            .join("data")
            .join(crate::history::HISTORY_FILE_NAME)
            .exists()
    );
}

#[test]
fn relaunch_private_guard_outlives_next_and_releases_only_for_a_new_public_queue() {
    for reopen in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        let (session, engine) = session_at(dir.path());
        session.dispatch(&private(true));
        open_queue(&session, &engine, &queue);
        session.dispatch(&private(false));
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        });
        report_loaded(&session, &engine);
        let projection = serde_json::to_value(playlist(&session)).unwrap();
        assert_eq!(
            projection["guest"], true,
            "the shell must keep guest navigation out of system recents"
        );
        if reopen {
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::OpenTitle {
                    source: MediaSource::local(queue.entries[0].local_path().unwrap()),
                    resume_from: None,
                },
            });
            report_loaded(&session, &engine);
            let projection = serde_json::to_value(playlist(&session)).unwrap();
            assert!(projection.get("guest").is_none());
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let saved = queue_resume::take(dir.path()).unwrap();
        assert_eq!(
            saved.map(|q| q.entries),
            reopen.then(|| vec![queue.entries[0].clone()])
        );
        let history = fs::read_to_string(
            dir.path()
                .join("data")
                .join(crate::history::HISTORY_FILE_NAME),
        )
        .unwrap_or_default();
        assert!(
            !history.contains("track-3.wav"),
            "guest navigation leaked into History"
        );
    }
}

#[test]
fn relaunch_keeps_a_playlist_file_that_leads_through_the_folder_above() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let lists = dir.path().join("lists");
    fs::create_dir(&lists).unwrap();
    let file = lists.join("album.m3u");
    fs::write(&file, "#EXTM3U\n../track-0.wav\n../track-1.wav\n").unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![MediaSource::local(&file)],
            subtitles: Vec::new(),
        },
    });
    assert!(wait_for(|| playlist(&session).items.len() == 2));
    report_loaded(&session, &engine);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    let saved = queue_resume::take(dir.path()).unwrap();
    assert_eq!(saved.expect("the saved queue").entries, queue.entries[..2]);
}

#[test]
fn relaunch_a_late_guest_add_cannot_cross_into_a_public_queue() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let (session, engine) = session_at(dir.path());
    let add = |index: usize| {
        format!(
            "ok-player://add?path={}",
            queue.entries[index].local_path().unwrap().display()
        )
    };
    session.dispatch(&private(true));
    {
        // Hold the state lock so neither link can be applied before the new open.
        let mut state = lock(&session.shared.state);
        assert_eq!(
            state.handle_link(&*session.shared.engine, &add(0), LinkOrigin::LaunchServices),
            DispatchResult::Applied {}
        );
        let leave = HistoryAction::SetPrivate { enabled: false };
        state.history_relaunch_boundary(&leave);
        state.history_action(&leave);
        state.dispatch_playlist(
            &*session.shared.engine,
            &PlaylistAction::OpenTitle {
                source: MediaSource::local(queue.entries[1].local_path().unwrap()),
                resume_from: None,
            },
        );
    }
    report_loaded(&session, &engine);
    session.dispatch(&Command::HandleLink {
        uri: add(2),
        origin: LinkOrigin::LaunchServices,
    });
    let chosen = MediaSource::local(queue.entries[2].local_path().unwrap());
    assert!(wait_for(|| playlist(&session)
        .items
        .iter()
        .any(|row| row.source == chosen)));
    let visible = playlist(&session);
    assert_eq!(visible.items.len(), 2);
    assert!(!visible.guest);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert_eq!(
        queue_resume::take(dir.path()).unwrap().unwrap().entries,
        queue.entries[1..=2]
    );
}

#[test]
fn relaunch_forget_close_and_resume_off_cancel_both_pending_and_future_saves() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    for command in [
        Command::History {
            action: HistoryAction::Clear {},
        },
        Command::History {
            action: HistoryAction::Remove {
                source: MediaSource::local(queue.entries[4].local_path().unwrap()),
            },
        },
        Command::Close {},
        resume(false),
    ] {
        let (session, engine) = session_at(dir.path());
        open_queue(&session, &engine, &queue);
        queue_resume::save(dir.path(), &queue).unwrap();
        session.dispatch(&command);
        assert_eq!(queue_resume::take(dir.path()).unwrap(), None, "{command:?}");
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        assert_eq!(queue_resume::take(dir.path()).unwrap(), None, "{command:?}");
    }
    let (session, _) = session_at(dir.path());
    queue_resume::save(dir.path(), &queue).unwrap();
    assert_eq!(
        session.dispatch(&Command::RestoreQueue {}),
        DispatchResult::NoOp {}
    );
    assert_eq!(session.snapshot().status, Status::Idle);
}

/// #1650: the drive of the last film is silent at the launch. Nobody has seen the queue, and it
/// stays until something replaces or forgets it.
#[test]
fn relaunch_a_queue_whose_disk_has_not_answered_stays_for_the_next_launch() {
    let history = |action| Command::History { action };
    let link = || Command::HandleLink {
        uri: "bad link".into(),
        origin: LinkOrigin::LaunchServices,
    };
    let dir = tempfile::tempdir().unwrap();
    let film = dir.path().join("other.mkv");
    fs::write(&film, b"fixture").unwrap();
    let empty = dir.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let title = || Command::Playlist {
        action: PlaylistAction::OpenTitle {
            source: MediaSource::local(&film),
            resume_from: None,
        },
    };
    let folder = || Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![MediaSource::local(&empty)],
            subtitles: Vec::new(),
        },
    };
    let clear = || history(HistoryAction::Clear {});
    let discard = || Command::DiscardQueueResume {};
    let cases = [
        (vec![], true),
        (vec![private(true)], true),
        (vec![private(true), private(false)], true),
        (vec![private(true), title(), private(false)], true),
        (vec![link()], true),
        (vec![folder()], true),
        (vec![resume(false)], false),
        (vec![clear()], false),
        (vec![private(true), clear()], false),
        (vec![private(true), discard()], true),
        (vec![private(true), discard(), clear()], false),
        (vec![private(true), link(), clear()], false),
        (vec![link(), clear()], false),
        (vec![title()], false),
        (vec![link(), title()], false),
        (vec![private(true), private(false), title()], false),
    ];
    for (meanwhile, stays) in cases {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        queue_resume::save(dir.path(), &queue).unwrap();
        let document = dir.path().join("queue-resume.json");
        let (session, _) = session_at(dir.path());
        let (unshown, _) = queue_resume::claim(dir.path()).unwrap().unwrap();
        let read = lock(&session.shared.state)
            .relaunch
            .start_silent_read(unshown);
        for command in &meanwhile {
            session.dispatch(command);
        }
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
        assert_eq!(document.exists(), stays, "a crash after {meanwhile:?}");
        // What is still open is not saved over it.
        session.dispatch(&private(true));
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop((read, session));
        let saved = queue_resume::take(dir.path()).unwrap();
        assert_eq!(saved, stays.then_some(queue), "{meanwhile:?}");
    }
}

/// #1670: the drive is still silent, and the viewer chooses something in the app. The shell says
/// nothing of a file that opens nothing.
#[test]
fn relaunch_a_queue_whose_disk_has_not_answered_is_lost_only_to_what_opens() {
    let dir = tempfile::tempdir().unwrap();
    let film = dir.path().join("chosen.mkv");
    fs::write(&film, b"media").unwrap();
    let film = MediaSource::from_item(&PlaylistItem::Local(film));
    let subtitle = Command::AddSubtitle {
        path: "/m/film.srt".to_owned(),
    };
    let open = Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![film],
            subtitles: Vec::new(),
        },
    };
    for (command, stays) in [(subtitle, true), (open, false)] {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        queue_resume::save(dir.path(), &queue).unwrap();
        let (session, _) = session_at(dir.path());
        let (unshown, _) = queue_resume::claim(dir.path()).unwrap().unwrap();
        let read = lock(&session.shared.state)
            .relaunch
            .start_silent_read(unshown);
        session.query(&Query::OpenPaths {
            paths: vec!["/m/report.pdf".to_owned()],
            folders: Vec::new(),
        });
        session.dispatch(&command);
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop((read, session));
        let saved = queue_resume::take(dir.path()).unwrap();
        assert_eq!(saved == Some(queue), stays, "{command:?}: {saved:?}");
    }
}

#[test]
fn relaunch_a_queue_that_nobody_has_seen_outlives_a_quit_after_a_private_session() {
    // Also one whose disk has failed, which the worker does not tell.
    for fails in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        queue_resume::save(dir.path(), &queue).unwrap();
        let (session, _) = session_at(dir.path());
        let (unshown, _) = queue_resume::claim(dir.path()).unwrap().unwrap();
        let read = lock(&session.shared.state)
            .relaunch
            .start_silent_read(unshown);
        if fails {
            drop(read);
            session.shared.signal.notify(); // as the worker does when it ends
            assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
        } else {
            session.dispatch(&private(true));
            session.dispatch(&private(false));
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        assert_eq!(queue_resume::take(dir.path()).unwrap(), Some(queue));
    }
}

/// The answer came, and the app is closed before it could be shown.
#[test]
fn relaunch_a_queue_that_was_read_and_not_shown_stays() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    queue_resume::save(dir.path(), &queue).unwrap();
    let (session, _) = session_at(dir.path());
    let (unshown, stored) = queue_resume::claim(dir.path()).unwrap().unwrap();
    let mut state = lock(&session.shared.state);
    let read = state.relaunch.start_silent_read(unshown);
    drop(state);
    let answer = stored.read().unwrap().unwrap();
    assert!(
        read.send(crate::session::relaunch::Read::Queue(answer))
            .is_ok()
    );
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let saved = queue_resume::take(dir.path()).unwrap().unwrap();
    assert_eq!((saved.entries, saved.index), (queue.entries, queue.index));
}

#[test]
fn relaunch_a_file_in_the_trash_leaves_a_queue_that_nobody_has_seen() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    queue_resume::save(dir.path(), &queue).unwrap();
    let (session, _) = session_at(dir.path());
    let (unshown, _) = queue_resume::claim(dir.path()).unwrap().unwrap();
    let read = lock(&session.shared.state)
        .relaunch
        .start_silent_read(unshown);
    trash(
        &session,
        MediaSource::local(queue.entries[0].local_path().unwrap()),
    );
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop((read, session));
    let saved = queue_resume::take(dir.path()).unwrap().expect("the rest");
    assert_eq!(saved.entries, queue.entries[1..]);
}

fn trash(session: &Session, source: MediaSource) {
    session.dispatch(&Command::History {
        action: HistoryAction::CommitTrashed { source },
    });
}

/// #1652: one file in the Trash cost all of Up Next at the next launch.
#[test]
fn relaunch_a_file_in_the_trash_takes_only_its_own_rows_out_of_the_saved_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    // Twice in it, before and after what plays.
    queue.entries[5] = queue.entries[0].clone();
    let gone = MediaSource::local(queue.entries[0].local_path().unwrap());
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    trash(&session, gone);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    let saved = queue_resume::take(dir.path()).unwrap().expect("the rest");
    assert_eq!(saved.entries, queue.entries[1..5]);
    assert_eq!((saved.index, saved.position), (1, 77.0));

    // Of a private session nothing is kept, as before.
    let (session, engine) = session_at(dir.path());
    session.dispatch(&private(true));
    open_queue(&session, &engine, &queue);
    trash(
        &session,
        MediaSource::local(queue.entries[4].local_path().unwrap()),
    );
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert_eq!(queue_resume::take(dir.path()).unwrap(), None);
}

#[test]
fn relaunch_unsupported_urls_prevent_a_partial_save() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![MediaSource {
                    kind: SourceKind::Url,
                    location: "https://example.org/media.wav?token=secret".into(),
                    path_bytes: None,
                }],
                mode: QueueMode::Append,
            },
        }),
        DispatchResult::Applied {}
    );
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert_eq!(queue_resume::take(dir.path()).unwrap(), None);
}

#[test]
fn relaunch_missing_or_corrupt_does_not_try_another_track() {
    for missing in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        queue_resume::save(dir.path(), &queue).unwrap();
        if missing {
            fs::remove_file(queue.current_path().unwrap()).unwrap();
        } else {
            fs::write(dir.path().join("queue-resume.json"), b"{").unwrap();
        }
        let (session, engine) = session_at(dir.path());
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
        assert_eq!(session.snapshot().status, Status::Idle);
        assert!(playlist(&session).items.is_empty());
        assert!(
            !engine
                .forwarded()
                .iter()
                .any(|c| matches!(c, Command::Open { .. }))
        );
    }
}

#[test]
fn relaunch_late_read_cannot_win_even_when_the_explicit_request_fails() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let chosen = MediaSource::local(queue.entries[1].local_path().unwrap());
    for command in [
        Command::Playlist {
            action: PlaylistAction::OpenTitle {
                source: chosen.clone(),
                resume_from: None,
            },
        },
        Command::HandleLaunchArgs {
            args: vec!["--".into()],
            origin: LinkOrigin::CommandLine,
        },
        Command::HandleLink {
            uri: "bad link".into(),
            origin: LinkOrigin::LaunchServices,
        },
        Command::DiscardQueueResume {},
        Command::Close {},
        Command::History {
            action: HistoryAction::Clear {},
        },
        private(true),
        resume(false),
    ] {
        let (session, _) = session_at(dir.path());
        // Hold the worker's exact reply channel across the intervening command.
        let worker = lock(&session.shared.state).relaunch.start_read();
        session.dispatch(&command);
        assert!(
            worker
                .send(crate::session::relaunch::Read::Queue(queue.clone()))
                .is_err(),
            "{command:?}"
        );
        let expected = matches!(command, Command::Playlist { .. }).then_some(&chosen);
        assert_eq!(session.snapshot().source.as_ref(), expected);
    }
}

fn pending_replacement(root: &Path) -> (Session, ResumeQueue, Vec<u8>) {
    let mut previous = fixture(root);
    let (session, engine) = session_at(root);
    open_queue(&session, &engine, &previous);
    previous.index = 1;
    previous.position = 12.0;
    queue_resume::save(root, &previous).unwrap();
    let bytes = fs::read(root.join("queue-resume.json")).unwrap();
    (session, previous, bytes)
}

#[test]
fn relaunch_failed_replacement_preserves_the_pending_document() {
    let dir = tempfile::tempdir().unwrap();
    let (session, previous, bytes) = pending_replacement(dir.path());
    let result =
        session.close_preparing(false, |_, _, _| Err(std::io::Error::other("write failed")));
    assert_eq!(result, rejected(RejectReason::Unavailable));
    assert_eq!(session.snapshot().status, Status::Idle);
    drop(session);
    assert_eq!(
        fs::read(dir.path().join("queue-resume.json")).unwrap(),
        bytes
    );
    assert_eq!(queue_resume::take(dir.path()).unwrap(), Some(previous));
    assert_eq!(queue_resume::take(dir.path()).unwrap(), None);
}

#[test]
fn relaunch_replacement_commits_only_if_still_current() {
    for clear in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, _, bytes) = pending_replacement(root);
        let session = Arc::new(session);
        let other = Arc::clone(&session);
        // Complete the real disk sync before testing the publication boundary.
        let expected =
            ResumeQueue::capture(lock(&session.shared.state).playlist.list(), 77.0).unwrap();
        let prepared = queue_resume::prepare(root, &expected).unwrap();
        let result = session.close_preparing(false, move |profile, snapshot, _| {
            assert_eq!(snapshot, &expected);
            assert_eq!(fs::read(profile.join("queue-resume.json"))?, bytes);
            if clear {
                other.dispatch(&Command::DiscardQueueResume {});
            }
            Ok(prepared)
        });
        assert!(matches!(result, DispatchResult::Accepted { .. }));
        drop(session);
        let saved = queue_resume::take(root).unwrap();
        if clear {
            assert!(saved.is_none());
        } else {
            let saved = saved.unwrap();
            assert_eq!((saved.index, saved.position), (2, 77.0));
        }
    }
}

/// The rows, the current one and where it starts, without the modes of Up Next.
fn place(queue: Option<ResumeQueue>) -> Option<(Vec<queue_resume::Entry>, usize, f64)> {
    queue.map(|queue| (queue.entries, queue.index, queue.position))
}

/// #1678: the disk of what plays says nothing, and the document is still written in time.
#[test]
fn relaunch_a_disk_that_does_not_answer_at_the_quit_costs_no_queue() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    // The document has all the time of a busy host, and the disk is not waited for that long.
    let answer = session.set_quit_answer_timeout(Duration::from_millis(500));
    assert_eq!(answer, WAIT_LIMIT / 2);
    let silence = queue_resume::silent_disk::Silence::of(queue.current_path().unwrap());
    let result = session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    let document = fs::read_to_string(dir.path().join("queue-resume.json")).unwrap();
    assert!(document.contains("no_answer"), "{document}");
    drop((silence, session));
    assert_eq!(
        place(queue_resume::take(dir.path()).unwrap()),
        place(Some(queue))
    );
}

/// #1678: a quit while the film that came back still loads cost all of Up Next.
#[test]
fn relaunch_a_quit_before_the_restored_film_loads_keeps_the_queue_and_its_place() {
    for fails in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = fixture(dir.path());
        if fails {
            // Nothing follows that would play in its place.
            queue.index = 5;
        }
        queue_resume::save(dir.path(), &queue).unwrap();
        // And again at the next launch.
        for _ in 0..2 {
            let (session, engine) = session_at(dir.path());
            session.dispatch(&Command::RestoreQueue {});
            assert!(wait_for(|| session.snapshot().status == Status::Opening));
            if fails {
                engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
                assert!(wait_for(|| session.snapshot().status != Status::Opening));
            }
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            });
            drop(session);
            let document = dir.path().join("queue-resume.json");
            assert!(document.exists(), "fails: {fails}");
        }
        assert_eq!(
            place(queue_resume::take(dir.path()).unwrap()),
            place(Some(queue))
        );
    }
}

/// #1678: Retry on the failure card opens the same row again, and its server is still silent.
#[test]
fn relaunch_a_quit_after_retry_of_the_restored_film_keeps_the_queue_and_its_place() {
    let jump = |index| Command::Playlist {
        action: PlaylistAction::Jump { index },
    };
    // The rows, whether the last one is the film once more, what Retry sends, and what stays.
    for (rows, twice, retry, stays) in [
        (6, false, Some(jump(5)), true),
        (1, false, None, true),
        (6, true, Some(jump(5)), true),
        (6, true, Some(jump(0)), false), // the other row of that film
        (6, false, Some(jump(4)), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = fixture(dir.path());
        if rows == 1 {
            leave_only(&queue, 0);
        }
        queue.entries.truncate(rows);
        queue.index = rows - 1;
        if twice {
            queue.entries[0] = queue.entries[rows - 1].clone();
        }
        queue_resume::save(dir.path(), &queue).unwrap();
        let (session, engine) = session_at(dir.path());
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
        assert!(wait_for(|| session.snapshot().status != Status::Opening));
        let retry = retry.unwrap_or_else(|| Command::Open {
            source: MediaSource::local(queue.current_path().unwrap()),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        });
        let result = session.dispatch(&retry);
        assert!(
            matches!(result, DispatchResult::Accepted { .. }),
            "{retry:?}: {result:?}"
        );
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let saved = place(queue_resume::take(dir.path()).unwrap());
        // A row that has not loaded has no place of its own, and never that of the film.
        let left = stays.then_some(queue);
        assert_eq!(saved, place(left), "{retry:?}");
    }
}

/// #1678: a film broke off while it played, and a quit beside its failure card lost Up Next.
#[test]
fn a_quit_beside_the_card_of_a_film_that_broke_off_keeps_the_queue_and_its_place() {
    let jump = |index| Command::Playlist {
        action: PlaylistAction::Jump { index },
    };
    // What the viewer does before the quit, and whether the queue is kept at that film.
    for (step, stays) in [
        (None, true),
        (Some(jump(5)), true),  // Retry, and the server is still silent
        (Some(jump(4)), false), // another row, which has not loaded
        (Some(private(true)), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = fixture(dir.path());
        queue.index = 5;
        let (session, engine) = session_at(dir.path());
        open_queue(&session, &engine, &queue);
        fail(&session, &engine);
        if let Some(step) = &step {
            session.dispatch(step);
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let saved = place(queue_resume::take(dir.path()).unwrap());
        assert_eq!(saved, place(stays.then_some(queue)), "{step:?}");
    }
}

/// The place where it broke off holds only until the film plays again.
#[test]
fn a_film_that_breaks_off_twice_is_kept_where_it_broke_off_last() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    queue.index = 5;
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    fail(&session, &engine);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 5 },
    });
    report_loaded(&session, &engine);
    engine.publish(|state| state.playback.time_pos = Some(120.0), vec![]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(120.0)));
    fail(&session, &engine);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    queue.position = 120.0;
    assert_eq!(
        place(queue_resume::take(dir.path()).unwrap()),
        place(Some(queue))
    );
}

/// It never loaded. The queue stays at it, from its beginning.
#[test]
fn a_quit_beside_the_card_of_a_film_that_never_opened_keeps_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    queue.index = 4;
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 5 },
    });
    fail(&session, &engine);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    (queue.index, queue.position) = (5, 0.0);
    assert_eq!(
        place(queue_resume::take(dir.path()).unwrap()),
        place(Some(queue))
    );
}

/// The viewer takes the film out of History beside its card, and presses Retry. The place where it
/// broke off is gone with the entry.
#[test]
fn a_place_that_was_forgotten_beside_the_card_does_not_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    let film = MediaSource::local(queue.entries[0].local_path().unwrap());
    let other = MediaSource::local(&dir.path().join("elsewhere").join("other.wav"));
    leave_only(&queue, 0);
    queue.entries.truncate(1);
    queue.index = 0;
    let remove = |source: &MediaSource| HistoryAction::Remove {
        source: source.clone(),
    };
    // What is forgotten, whether Retry fails as well, and the place that is kept.
    for (forgets, fails, kept) in [
        (HistoryAction::Clear {}, false, None),
        (HistoryAction::Clear {}, true, Some(0.0)),
        (remove(&film), false, None),
        (remove(&film), true, Some(0.0)),
        (remove(&other), false, Some(77.0)),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (session, engine) = session_at(root.path());
        open_queue(&session, &engine, &queue);
        fail(&session, &engine);
        let said = format!("{forgets:?}, fails: {fails}");
        session.dispatch(&Command::History { action: forgets });
        let retry = session.dispatch(&open_one(&film));
        assert!(matches!(retry, DispatchResult::Accepted { .. }), "{said}");
        if fails {
            fail(&session, &engine);
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let saved = queue_resume::take(root.path()).unwrap();
        assert_eq!(saved.map(|queue| queue.position), kept, "{said}");
    }
}

/// The file is gone, and the viewer confirms that its entry goes too.
#[test]
fn the_place_of_a_missing_file_goes_with_its_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    queue.index = 5;
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    fail(&session, &engine);
    let kept = || {
        let state = lock(&session.shared.state);
        state.relaunch.restoring.as_ref().map(|(_, place)| *place)
    };
    assert_eq!(kept(), Some(77.0));
    let film = queue.current_path().unwrap().to_owned();
    fs::remove_file(&film).unwrap();
    session.dispatch(&Command::History {
        action: HistoryAction::RemoveMissing {
            sources: vec![MediaSource::local(&film)],
        },
    });
    assert_eq!(kept(), Some(0.0));
}

/// Retry on the failure card. An open of the same file replaces all of Up Next, so a shell jumps.
#[test]
fn retry_of_a_local_file_keeps_up_next_only_as_a_jump() {
    for jumps in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        let (session, engine) = session_at(dir.path());
        open_queue(&session, &engine, &queue);
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        });
        engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        if !jumps {
            leave_only(&queue, 3);
        }
        let result = session.dispatch(&if jumps {
            Command::Playlist {
                action: PlaylistAction::Jump { index: 3 },
            }
        } else {
            Command::Open {
                source: MediaSource::local(queue.entries[3].local_path().unwrap()),
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }
        });
        assert!(matches!(result, DispatchResult::Accepted { .. }));
        let left = playlist(&session);
        let expected = if jumps { (6, Some(3)) } else { (1, Some(0)) };
        assert_eq!((left.items.len(), left.current_index), expected);
    }
}

fn open_one(source: &MediaSource) -> Command {
    Command::Open {
        source: source.clone(),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    }
}

/// #1678: a film that was opened alone does not load. Retry opened it with its whole folder, and
/// the next file of it played when the film was over.
#[test]
fn retry_of_a_file_that_is_alone_leaves_it_alone() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let film = MediaSource::local(queue.entries[2].local_path().unwrap());
    let (session, engine) = session_at(dir.path());
    let rows = |session: &Session| playlist(session).items.len();
    let settled = |session: &Session| {
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
    };
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenTitle {
            source: film.clone(),
            resume_from: None,
        },
    });
    for _ in 0..2 {
        engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
        assert!(wait_for(|| session.snapshot().status == Status::Ended));
        let opened = session.dispatch(&open_one(&film));
        assert!(matches!(opened, DispatchResult::Accepted { .. }));
        assert_eq!(session.snapshot().source.as_ref(), Some(&film));
        settled(&session);
        assert_eq!(rows(&session), 1);
    }
    report_loaded(&session, &engine);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    session.snapshot();
    assert_eq!(session.snapshot().source.as_ref(), Some(&film));

    // It has not failed now. An open of the file is no Retry, and takes its folder along.
    session.dispatch(&open_one(&film));
    settled(&session);
    assert_eq!(rows(&session), 6);
}

/// Another file is asked for, or a start is.
#[test]
fn an_open_after_a_failure_that_is_no_retry_still_takes_the_folder_along() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let [film, other] =
        [2, 3].map(|row| MediaSource::local(queue.entries[row].local_path().unwrap()));
    let from = |seconds| Command::Open {
        source: film.clone(),
        resume_from: Some(seconds),
        audio_track: None,
        subtitle_track: None,
    };
    for next in [open_one(&other), from(5.0)] {
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open_title(&film));
        fail(&session, &engine);
        session.dispatch(&next);
        assert!(wait_for(|| playlist(&session).items.len() == 6), "{next:?}");
    }
}

fn open_title(source: &MediaSource) -> Command {
    Command::Playlist {
        action: PlaylistAction::OpenTitle {
            source: source.clone(),
            resume_from: None,
        },
    }
}

fn fail(session: &Session, engine: &FakeState) {
    engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
}

/// How the queue before it was opened does not count, nor does an address or one row of several.
#[test]
fn retry_leaves_only_a_file_alone_that_was_opened_alone() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let [film, other] =
        [2, 3].map(|row| MediaSource::local(queue.entries[row].local_path().unwrap()));
    let rows = |session: &Session| playlist(session).items.len();
    let settled = |session: &Session| {
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
    };
    let (session, engine) = session_at(dir.path());
    session.dispatch(&open_one(&other));
    assert!(wait_for(|| rows(&session) == 6));
    session.dispatch(&open_title(&film));
    fail(&session, &engine);
    session.dispatch(&open_one(&film));
    settled(&session);
    assert_eq!(rows(&session), 1);

    // Two rows were chosen. An open of one of them is another choice.
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::OpenSaved {
            sources: vec![film.clone(), other],
            index: 0,
            youtube_titles: Vec::new(),
        },
    });
    fail(&session, &engine);
    session.dispatch(&open_one(&film));
    assert!(wait_for(|| rows(&session) == 6));

    // An address has no folder, and its open does more than play a row.
    let clip = MediaSource {
        kind: SourceKind::Url,
        location: "https://example.org/clip.mp4".into(),
        path_bytes: None,
    };
    let mut state = lock(&session.shared.state);
    state.dispatch_player_with_resume(&*session.shared.engine, &open_one(&clip), false);
    state.end_failed = true;
    assert_eq!(state.playlist.list().len(), 1);
    assert_eq!(state.retry_alone(&open_one(&clip)), None);
}

/// The drive is away, and the folder it was mounted at stays: that answers, and is empty.
#[test]
fn an_empty_mount_point_is_not_the_folder_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let [nas, away] = ["nas", "away"].map(|name| dir.path().join(name));
    fs::create_dir(&nas).unwrap();
    let queue = fixture(&nas);
    let episode = MediaSource::local(queue.entries[2].local_path().unwrap());
    // What another program has left there meanwhile says nothing either.
    for other in [false, true] {
        fs::rename(&nas, &away).unwrap();
        fs::create_dir(&nas).unwrap();
        if other {
            fs::write(nas.join("other.wav"), b"media").unwrap();
        }
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open_one(&episode));
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
        assert_eq!(playlist(&session).items.len(), 1 + usize::from(other));
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::ClearQueue {},
        });
        fail(&session, &engine);
        fs::remove_dir_all(&nas).unwrap();
        fs::rename(&away, &nas).unwrap();
        session.dispatch(&open_one(&episode));
        assert!(
            wait_for(|| playlist(&session).items.len() == 6),
            "other: {other}"
        );
    }
}

/// A slow folder: the viewer goes on to another film and takes the file out whose folder it is.
#[test]
fn a_folder_that_is_still_read_does_not_fill_the_queue_that_its_file_has_left() {
    let dir = tempfile::tempdir().unwrap();
    let [shows, films] = ["shows", "films"].map(|name| dir.path().join(name));
    for folder in [&shows, &films] {
        fs::create_dir(folder).unwrap();
    }
    let [episodes, others] = [&shows, &films].map(|folder| fixture(folder).entries);
    let source = |entry: &queue_resume::Entry| MediaSource::local(entry.local_path().unwrap());
    let (episode, film) = (source(&episodes[2]), source(&others[0]));
    for (moves_on, action) in [
        (true, PlaylistAction::ClearQueue {}),
        (true, PlaylistAction::Remove { index: 0 }),
        (false, PlaylistAction::ClearQueue {}),
        (false, PlaylistAction::Remove { index: 1 }),
    ] {
        let (session, _engine) = session_at(dir.path());
        {
            // What was read is taken with this lock only.
            let mut state = lock(&session.shared.state);
            let engine = &*session.shared.engine;
            state.dispatch_player_with_resume(engine, &open_one(&episode), false);
            let add = PlaylistAction::Queue {
                sources: vec![film.clone()],
                mode: QueueMode::Append,
            };
            state.dispatch_playlist(engine, &add);
            if moves_on {
                state.dispatch_playlist(engine, &PlaylistAction::Jump { index: 1 });
            }
            assert!(state.playlist.is_reading());
            state.dispatch_playlist(engine, &action);
            assert_eq!(state.playlist.list().len(), 1);
            assert_eq!(state.playlist.is_reading(), !moves_on, "{action:?}");
        }
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
        // The folder of the file that is still there comes, as it was opened with it.
        let rows = if moves_on { 1 } else { 6 };
        assert_eq!(playlist(&session).items.len(), rows, "{action:?}");
    }
}

/// What the viewer has taken out of Up Next does not come back with Retry, and the folder of a row
/// that was only added does not come at all.
#[test]
fn retry_brings_nothing_back_that_was_taken_out_of_up_next() {
    let dir = tempfile::tempdir().unwrap();
    let [shows, films] = ["shows", "films"].map(|name| dir.path().join(name));
    for folder in [&shows, &films] {
        fs::create_dir(folder).unwrap();
    }
    let [episodes, others] = [&shows, &films].map(|folder| fixture(folder).entries);
    let source = |entry: &queue_resume::Entry| MediaSource::local(entry.local_path().unwrap());
    let (episode, film) = (source(&episodes[2]), source(&others[0]));
    let act = |action| Command::Playlist { action };
    let settled = |session: &Session| {
        assert!(wait_for(|| !lock(&session.shared.state)
            .playlist
            .is_reading()));
    };
    let add = act(PlaylistAction::Queue {
        sources: vec![film.clone()],
        mode: QueueMode::Append,
    });
    // Whether the film from the other folder plays, and how the queue comes down to one row.
    for (moves_on, takes_out) in [
        (false, "clear"),
        (true, "clear"),
        (true, "remove"),
        (true, "trash"),
    ] {
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open_one(&episode));
        assert!(wait_for(|| playlist(&session).items.len() == 6));
        let mut front = &episode;
        if moves_on {
            session.dispatch(&add);
            session.dispatch(&act(PlaylistAction::Jump { index: 6 }));
            front = &film;
        }
        match takes_out {
            "clear" => drop(session.dispatch(&act(PlaylistAction::ClearQueue {}))),
            "remove" => (0..6).for_each(|_| {
                session.dispatch(&act(PlaylistAction::Remove { index: 0 }));
            }),
            _ => episodes
                .iter()
                .for_each(|entry| trash(&session, source(entry))),
        }
        assert_eq!(playlist(&session).items.len(), 1, "{takes_out}");
        fail(&session, &engine);
        session.dispatch(&open_one(front));
        settled(&session);
        let left = playlist(&session);
        assert_eq!(left.items.len(), 1, "{moves_on}, {takes_out}");
        assert_eq!(left.items[0].source, *front);
    }

    // A folder that was never read is still owed to its own file, whatever was added and taken out.
    let away = dir.path().join("away");
    for moves_on in [false, true] {
        fs::rename(&shows, &away).unwrap();
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open_one(&episode));
        settled(&session);
        session.dispatch(&add);
        if moves_on {
            session.dispatch(&act(PlaylistAction::Jump { index: 1 }));
        }
        session.dispatch(&act(PlaylistAction::ClearQueue {}));
        fail(&session, &engine);
        fs::rename(&away, &shows).unwrap();
        let front = if moves_on { &film } else { &episode };
        session.dispatch(&open_one(front));
        settled(&session);
        let rows = if moves_on { 1 } else { 6 };
        assert!(
            wait_for(|| playlist(&session).items.len() == rows),
            "{moves_on}"
        );
    }

    // Nor is it owed any more once the viewer has opened that file alone.
    fs::rename(&shows, &away).unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&open_one(&episode));
    settled(&session);
    session.dispatch(&open_title(&episode));
    fail(&session, &engine);
    fs::rename(&away, &shows).unwrap();
    session.dispatch(&open_one(&episode));
    settled(&session);
    assert_eq!(playlist(&session).items.len(), 1);
}

/// An episode was opened with its folder while the drive was away for a moment: neither could be
/// read. Once the drive is back, Retry brings the folder too.
#[test]
fn retry_of_a_file_whose_folder_could_not_be_read_reads_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let [drive, away] = ["drive", "away"].map(|name| dir.path().join(name));
    fs::create_dir(&drive).unwrap();
    let queue = fixture(&drive);
    let episode = MediaSource::local(queue.entries[2].local_path().unwrap());
    let opens = Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![episode.clone()],
            subtitles: Vec::new(),
        },
    };
    for open in [opens, open_one(&episode)] {
        fs::rename(&drive, &away).unwrap();
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open);
        let reading = |session: &Session| lock(&session.shared.state).playlist.is_reading();
        assert!(wait_for(|| !reading(&session)));
        fail(&session, &engine);
        // And once more while it is still away.
        session.dispatch(&open_one(&episode));
        assert!(wait_for(|| !reading(&session)));
        fail(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 1);
        fs::rename(&away, &drive).unwrap();
        session.dispatch(&open_one(&episode));
        assert!(wait_for(|| playlist(&session).items.len() == 6), "{open:?}");
        assert_eq!(playlist(&session).current_index, Some(2));
    }
}

/// History was cleared, or lost the film, while its failure was shown. Retry is an open like any
/// other: the next launch brings the film back.
#[test]
fn retry_after_history_was_cleared_comes_back_at_the_next_launch() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let film = MediaSource::local(queue.entries[2].local_path().unwrap());
    for action in [
        HistoryAction::Clear {},
        HistoryAction::Remove {
            source: film.clone(),
        },
    ] {
        let (session, engine) = session_at(dir.path());
        session.dispatch(&open_title(&film));
        fail(&session, &engine);
        session.dispatch(&Command::History {
            action: action.clone(),
        });
        session.dispatch(&open_one(&film));
        report_loaded(&session, &engine);
        assert_eq!(playlist(&session).items.len(), 1);
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let saved = place(queue_resume::take(dir.path()).unwrap());
        let film = vec![queue.entries[2].clone()];
        assert_eq!(saved, Some((film, 0, 77.0)), "{action:?}");
    }
}

/// The viewer has dropped another folder, and it is still read.
#[test]
fn retry_of_a_file_that_is_alone_leaves_it_alone_while_something_else_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let film = MediaSource::local(queue.entries[2].local_path().unwrap());
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&open_title(&film));
    fail(&session, &engine);
    {
        // What was read is taken with this lock only.
        let mut state = lock(&session.shared.state);
        let engine = &*session.shared.engine;
        let drop = PlaylistAction::Open {
            sources: vec![MediaSource::local(&other)],
            subtitles: Vec::new(),
        };
        let applied = state.dispatch_playlist(engine, &drop);
        assert_eq!(applied, DispatchResult::Applied {});
        assert!(state.playlist.is_opening());
        state.dispatch_player_with_resume(engine, &open_one(&film), false);
        assert!(
            !state.playlist.is_reading(),
            "neither that nor its own folder"
        );
    }
    assert_eq!(playlist(&session).items.len(), 1);
    assert_eq!(session.snapshot().source, Some(film));
}

/// #1673: the address of a Jellyfin title ends with the content policy it was given under. Up Next
/// stops at that title and says so. It does not go on to the one behind it.
#[test]
fn up_next_stops_at_a_jellyfin_title_whose_address_was_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let film = MediaSource {
        kind: SourceKind::Url,
        location: "okpjellyfin://withdrawn/Film.mkv".into(),
        path_bytes: None,
    };
    let (session, engine) = session_at(dir.path());
    open_queue(&session, &engine, &queue);
    // As a row of a saved playlist once its policy is over.
    let row = MediaSource::local(queue.entries[3].local_path().unwrap()).to_item();
    lock(&session.shared.state)
        .playlist
        .authorized_row(&row, film.to_item());
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(
        || session.snapshot().source.as_ref() == Some(&film)
    ));
    engine.publish(|_| {}, vec![ended(EndFileReason::Error(-13))]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    let left = playlist(&session);
    assert_eq!((left.items.len(), left.current_index), (6, Some(3)));
    assert_eq!(session.snapshot().source, Some(film));
}

/// #1678: the player is started without the drive of the last film and closed again.
#[cfg(unix)]
#[test]
fn relaunch_a_launch_without_the_drive_leaves_the_queue_for_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let [drive, away] = ["drive", "away"].map(|name| dir.path().join(name));
    fs::create_dir(&drive).unwrap();
    let queue = fixture(&drive);
    queue_resume::save(dir.path(), &queue).unwrap();
    fs::rename(&drive, &away).unwrap();
    fs::create_dir(&drive).unwrap();
    let (session, _) = session_at(dir.path());
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| !lock(&session.shared.state).relaunch.reading()));
    assert_eq!(session.snapshot().status, Status::Idle);
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    fs::remove_dir(&drive).unwrap();
    fs::rename(&away, &drive).unwrap();
    let (session, _) = session_at(dir.path());
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    assert_eq!(playlist(&session).items.len(), queue.entries.len());
}

/// What the viewer did meanwhile counts, not the place it was to start at.
#[test]
fn relaunch_a_restored_film_that_loads_is_replaced_or_forgotten_is_not_saved_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let other = MediaSource::local(queue.entries[4].local_path().unwrap());
    let history = |action| Command::History { action };
    let cases = [
        vec![history(HistoryAction::Clear {})],
        vec![history(HistoryAction::Remove {
            source: other.clone(),
        })],
        vec![Command::Close {}],
        vec![resume(false)],
        vec![private(true)],
        vec![private(true), private(false)],
        vec![Command::Playlist {
            action: PlaylistAction::OpenTitle {
                source: other,
                resume_from: None,
            },
        }],
    ];
    let quit = |session: Session| {
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        queue_resume::take(dir.path()).unwrap()
    };
    let opening = || {
        queue_resume::save(dir.path(), &queue).unwrap();
        let (session, engine) = session_at(dir.path());
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(|| session.snapshot().status == Status::Opening));
        (session, engine)
    };
    let (session, engine) = opening();
    engine.publish(
        |state| {
            state.playback.time_pos = Some(120.0);
            state.playback.duration = Some(180.0);
        },
        vec![file_loaded()],
    );
    assert!(wait_for(|| session.snapshot().status != Status::Opening));
    assert!(wait_for(|| session.snapshot().time_pos == Some(120.0)));
    assert_eq!(quit(session).expect("the queue").position, 120.0);
    for commands in cases {
        let (session, _) = opening();
        for command in &commands {
            session.dispatch(command);
        }
        let saved = place(quit(session));
        assert_ne!(saved, place(Some(queue.clone())), "{commands:?}");
        // The settings are kept on disk.
        let _ = fs::remove_file(dir.path().join("settings.json"));
    }
}

#[test]
fn relaunch_timeout_cannot_publish_a_late_save() {
    check_late_save(false);
    check_late_save(true);
}

fn check_late_save(has_previous: bool) {
    // A quit gives up on a hung volume within seconds.
    const _: () = assert!(QUIT_SAVE_TIMEOUT.as_millis() < 3_000);
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    let (session, engine) = session_at(dir.path());
    session.set_quit_save_timeout(QUIT_SAVE_TIMEOUT);
    open_queue(&session, &engine, &queue);
    let pending = dir.path().join("queue-resume.json");
    let before = has_previous.then(|| {
        queue_resume::save(dir.path(), &queue).unwrap();
        fs::read(&pending).unwrap()
    });
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    let (reached, held_since) = std::sync::mpsc::channel();
    let result = session.close_preparing(false, move |profile, snapshot, _| {
        reached.send(Instant::now()).unwrap();
        // A simulated slow media volume, held until the test releases it after
        // the quit. Never leave a runaway test thread.
        wait.recv_timeout(WAIT_LIMIT).unwrap();
        let staged = queue_resume::prepare(profile, snapshot);
        finished.send(staged.is_ok()).unwrap();
        staged
    });
    let returned = Instant::now();
    assert!(matches!(
        result,
        DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            ..
        }
    ));
    // Timed from the moment the volume stalls, so no disk sync is in it.
    let waited = returned - held_since.recv_timeout(WAIT_LIMIT).unwrap();
    assert!(
        waited < Duration::from_secs(10),
        "the quit waited {waited:?} for a hung volume"
    );
    // The volume is still held, so the quit returned without waiting for it.
    assert_eq!(
        done.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty),
        "the quit waited for the slow volume"
    );
    assert_eq!(session.snapshot().status, Status::Idle);
    drop(session);
    let after = fs::read(pending);
    let mut newer = queue.clone();
    newer.index = 1;
    queue_resume::save(dir.path(), &newer).unwrap();
    release.send(()).unwrap();
    assert!(done.recv_timeout(WAIT_LIMIT).unwrap());
    assert_eq!(queue_resume::take(dir.path()).unwrap(), Some(newer));
    if let Some(before) = before {
        assert_eq!(after.unwrap(), before);
    } else {
        assert_eq!(after.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}

#[test]
fn relaunch_eof_before_play_cannot_advance_or_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let queue = fixture(dir.path());
    queue_resume::save(dir.path(), &queue).unwrap();
    let (session, engine) = session_at(dir.path());
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    loaded(&engine, 77.0);
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(playlist(&session).current_index, Some(queue.index));
    assert_eq!(
        engine
            .forwarded()
            .iter()
            .filter(|c| matches!(c, Command::Open { .. }))
            .count(),
        1
    );
}

const NEWER_VIDEO: &str = "https://www.youtube.com/watch?v=SampleVid01";

fn paused_history_fixture(root: &Path, hidden: bool) -> (ResumeQueue, PathBuf, String, i64) {
    use okp_core::history::{FileEntry, History};
    let queue = fixture(root);
    queue_resume::save(root, &queue).unwrap();
    let local = queue.current_path().unwrap().to_str().unwrap().to_owned();
    let recent = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64 - 60;
    let mut history = History::default();
    let mut row = FileEntry {
        position: 77.0,
        duration: 180.0,
        updated_at_unix: recent - 120,
        ..Default::default()
    };
    row.view.hidden_from_history = hidden;
    row.view.hidden_from_continue = hidden;
    history.files.insert(local.clone(), row);
    history.files.insert(
        NEWER_VIDEO.to_owned(),
        FileEntry {
            position: 45.0,
            duration: 180.0,
            updated_at_unix: recent,
            title: Some("More recent video".to_owned()),
            ..Default::default()
        },
    );
    fs::create_dir_all(root.join("data")).unwrap();
    let file = root.join("data").join(crate::history::HISTORY_FILE_NAME);
    fs::write(&file, serde_json::to_vec(&history).unwrap()).unwrap();
    (queue, file, local, recent)
}

fn restore_paused(root: &Path) -> (Session, Arc<FakeState>) {
    let (session, engine) = session_at(root);
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    report_loaded(&session, &engine);
    assert_eq!(session.snapshot().status, Status::Paused);
    (session, engine)
}

#[test]
fn relaunch_passive_load_keeps_newer_youtube_first_and_queue_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let (queue, file, local, recent) = paused_history_fixture(dir.path(), false);
    let (session, _engine) = restore_paused(dir.path());
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let saved = queue_resume::take(dir.path()).unwrap().unwrap();
    assert_eq!(saved.entries, queue.entries);
    assert_eq!(saved.position, 77.0);
    let (next, _) = session_at(dir.path());
    let QueryResult::History {
        result: crate::history::HistoryQueryResult::WelcomeShelf { entries, .. },
    } = next.query(&Query::History {
        query: crate::history::HistoryQuery::ContinueWatching {
            limit: 5,
            utc_offset_seconds: 0,
            remote: vec![],
        },
    })
    else {
        panic!("missing Continue Watching");
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].source.location, NEWER_VIDEO);
    let history = okp_core::history::History::load(&fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(history.files[NEWER_VIDEO].updated_at_unix, recent);
    assert_eq!(history.files[&local].updated_at_unix, recent - 120);
}

#[test]
fn relaunch_passive_load_respects_dismissal_until_play_or_explicit_reopen() {
    for play in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (queue, file, local, recent) = paused_history_fixture(dir.path(), true);
        let (session, engine) = restore_paused(dir.path());
        if play {
            session.dispatch(&Command::SetPaused { paused: false });
            engine.publish(
                |state| {
                    state.playback.paused = false;
                    state.playback.time_pos = Some(82.0);
                },
                vec![],
            );
            assert!(wait_for(|| session.snapshot().status == Status::Playing
                && session.snapshot().time_pos == Some(82.0)));
        } else {
            session.dispatch(&open(
                queue.entries[0].local_path().unwrap().to_str().unwrap(),
            ));
            report_loaded(&session, &engine);
            assert_eq!(
                session.snapshot().source,
                Some(MediaSource::local(queue.entries[0].local_path().unwrap()))
            );
            engine.publish(|state| state.playback.time_pos = Some(35.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(35.0)));
        }
        session.dispatch(&Command::Close {});
        drop(session);
        let history = okp_core::history::History::load(&fs::read_to_string(file).unwrap()).unwrap();
        let row = &history.files[&local];
        assert_eq!(row.view.hidden_from_history, !play);
        assert_eq!(row.view.hidden_from_continue, !play);
        if play {
            assert!(row.updated_at_unix > recent);
            assert_eq!(row.position, 82.0);
        } else {
            assert_eq!(row.updated_at_unix, recent - 120);
            assert!(
                history
                    .files
                    .contains_key(queue.entries[0].local_path().unwrap().to_str().unwrap())
            );
        }
    }
}

mod mixed;
mod network;
mod play_next;

#[test]
fn mac_private_local_queue_returns_in_place_with_its_public_rows_and_modes() {
    for edits in [false, true] {
        for plays_after in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let queue = fixture(dir.path());
            let (session, engine) = session_at(dir.path());
            lock(&session.shared.state)
                .relaunch
                .closes_on_private_switch = true;
            let edit = |action| session.dispatch(&Command::Playlist { action });
            open_queue(&session, &engine, &queue);
            edit(PlaylistAction::SetRepeat {
                mode: RepeatMode::All,
            });
            let before = playlist(&session);
            let load = session.snapshot().source;
            let commands = engine.forwarded().len();
            session.dispatch(&private(true));
            assert_eq!(session.snapshot().source, load);
            assert!(playlist(&session).guest);
            if edits {
                edit(PlaylistAction::Remove { index: 0 });
                edit(PlaylistAction::PlayNext { index: 4 });
                edit(PlaylistAction::SetShuffle {
                    enabled: true,
                    seed: Some(8),
                });
                edit(PlaylistAction::SetRepeat {
                    mode: RepeatMode::One,
                });
                assert_ne!(playlist(&session).items, before.items);
                assert!(playlist(&session).shuffle);
                edit(PlaylistAction::ClearQueue {});
                assert_eq!(playlist(&session).items.len(), 1);
                let extra = dir.path().join("private.wav");
                fs::write(&extra, b"private media").unwrap();
                edit(PlaylistAction::Queue {
                    sources: vec![MediaSource::local(&extra)],
                    mode: QueueMode::PlayNext,
                });
                assert!(wait_for(|| playlist(&session).items.len() == 2));
            }
            engine.publish(|state| state.playback.time_pos = Some(90.0), vec![]);
            assert!(wait_for(|| session.snapshot().time_pos == Some(90.0)));
            session.dispatch(&private(false));

            let returned = playlist(&session);
            assert!(!returned.guest);
            assert_eq!(returned.items, before.items);
            assert_eq!(returned.current_index, before.current_index);
            assert_eq!(returned.repeat, before.repeat);
            assert_eq!(returned.shuffle, before.shuffle);
            assert_eq!(session.snapshot().source, load);
            assert_eq!(session.snapshot().status, Status::Playing);
            assert_eq!(session.snapshot().time_pos, Some(90.0));
            assert!(
                !engine.forwarded()[commands..]
                    .iter()
                    .any(|cmd| matches!(cmd, Command::Open { .. } | Command::Close {}))
            );

            if plays_after {
                engine.publish(|state| state.playback.time_pos = Some(91.0), vec![]);
                assert!(wait_for(|| session.snapshot().time_pos == Some(91.0)));
            }
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            });
            let saved = queue_resume::take(dir.path()).unwrap().unwrap();
            assert_eq!(saved.entries, queue.entries);
            assert_eq!(saved.index, queue.index);
            assert_eq!(saved.position, if plays_after { 91.0 } else { 77.0 });
        }
    }
}

fn private_local_at_37(root: &Path) -> (Session, Arc<FakeState>, ResumeQueue) {
    let queue = fixture(root);
    let (session, engine) = session_at(root);
    lock(&session.shared.state)
        .relaunch
        .closes_on_private_switch = true;
    open_queue(&session, &engine, &queue);
    report_position(&session, &engine, 37.0, false);
    (session, engine, queue)
}

fn report_position(session: &Session, engine: &FakeState, position: f64, paused: bool) {
    engine.publish(
        |state| {
            state.playback.time_pos = Some(position);
            state.playback.paused = paused;
        },
        vec![],
    );
    let status = if paused {
        Status::Paused
    } else {
        Status::Playing
    };
    assert!(wait_for(|| {
        let snapshot = session.snapshot();
        snapshot.time_pos == Some(position) && snapshot.status == status
    }));
}

fn history_file(root: &Path) -> PathBuf {
    root.join("data").join(crate::history::HISTORY_FILE_NAME)
}

fn read_history(root: &Path) -> Option<okp_core::history::History> {
    let text = match fs::read_to_string(history_file(root)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("{error}"),
    };
    Some(okp_core::history::History::load(&text).unwrap())
}

fn add_bookmark(session: &Session) -> crate::chapters::ChaptersActionResult {
    let DispatchResult::Chapters { result } = session.dispatch(&Command::Chapters {
        action: crate::chapters::ChaptersAction::AddBookmark {
            time: None,
            title: None,
        },
    }) else {
        panic!("missing bookmark result");
    };
    result
}

#[test]
fn mac_private_history_keeps_37_when_closed_at_80() {
    for quit in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine, queue) = private_local_at_37(root);
        let key = queue.entries[queue.index]
            .local_path()
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            !history_file(root).exists(),
            "the periodic save has not run"
        );

        session.dispatch(&private(true));
        let position =
            read_history(root).and_then(|history| history.files.get(key).map(|row| row.position));
        assert_eq!(
            position,
            Some(37.0),
            "public progress must be written at entry"
        );
        let before = fs::read(history_file(root)).unwrap();
        report_position(&session, &engine, 80.0, false);
        session.dispatch(&Command::SetSpeed { speed: 1.5 });
        session.dispatch(&Command::SetPaused { paused: true });
        report_position(&session, &engine, 80.0, true);
        assert_eq!(
            add_bookmark(&session),
            crate::chapters::ChaptersActionResult::Suppressed {
                message: "Private session — bookmark not saved".into(),
            }
        );
        assert_eq!(fs::read(history_file(root)).unwrap(), before);
        let (_, checkpoint) = queue_resume::claim(root).unwrap().unwrap();
        assert_eq!(checkpoint.read().unwrap().unwrap().position, 37.0);

        session.dispatch(&private(false));
        let close = if quit {
            Command::CloseForQuit {
                queue_incomplete: false,
            }
        } else {
            Command::Close {}
        };
        assert!(matches!(
            session.dispatch(&close),
            DispatchResult::Accepted { .. }
        ));
        drop(session);
        let history = read_history(root).unwrap();
        assert_eq!(history.files[key].position, 37.0);
        assert_eq!(history.files[key].preferences.speed, None);
        assert!(history.files[key].bookmarks.is_empty());
        let saved = queue_resume::take(root).unwrap();
        assert_eq!(saved.map(|queue| queue.position), quit.then_some(37.0));
    }
}

#[test]
fn mac_private_history_records_95_and_a_bookmark_after_playing_publicly() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine, queue) = private_local_at_37(root);
    let key = queue.entries[queue.index]
        .local_path()
        .unwrap()
        .to_str()
        .unwrap();
    session.dispatch(&private(true));
    report_position(&session, &engine, 80.0, false);
    session.dispatch(&private(false));
    report_position(&session, &engine, 95.0, false);
    session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Subtitle,
        id: None,
    });
    let result = add_bookmark(&session);
    assert!(
        matches!(result, crate::chapters::ChaptersActionResult::Done { .. }),
        "{result:?}"
    );

    assert!(matches!(
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false
        }),
        DispatchResult::Accepted { .. }
    ));
    drop(session);
    let history = read_history(root).unwrap();
    assert_eq!(history.files[key].position, 95.0);
    assert_eq!(history.files[key].bookmarks, vec![95.0]);
    assert_eq!(history.files[key].preferences.subtitle_enabled, Some(false));
    assert_eq!(queue_resume::take(root).unwrap().unwrap().position, 95.0);
}

#[test]
fn mac_private_local_queue_hides_and_restores_jellyfin_placeholders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let files = fixture(root);
    let local =
        |index: usize| PlaylistItem::Local(files.entries[index].local_path().unwrap().into());
    let jellyfin = |item| {
        let film = queue_resume::JellyfinRef {
            profile: "a".repeat(64),
            item: uuid::Uuid::from_u128(item),
            edition: "original".into(),
        };
        PlaylistItem::Url(film.unavailable_row())
    };
    let mut mixed = okp_core::playlist::Playlist::default();
    mixed.reset(
        vec![local(0), jellyfin(1), local(1), jellyfin(2)],
        &local(0),
    );
    let queue = ResumeQueue::capture(&mixed, 77.0).unwrap();
    queue_resume::save(root, &queue).unwrap();
    let (session, engine) = restore_paused(root);
    lock(&session.shared.state)
        .relaunch
        .closes_on_private_switch = true;
    session.dispatch(&Command::SetPaused { paused: false });
    report_position(&session, &engine, 78.0, false);

    let rows = || {
        playlist(&session)
            .items
            .into_iter()
            .map(|row| row.source)
            .collect::<Vec<_>>()
    };
    let sources = rows();
    assert_eq!(sources.len(), 4);
    for index in [1, 3] {
        assert!(okp_core::jellyfin::is_resume_placeholder(
            &sources[index].location
        ));
    }
    let locals = [sources[0].clone(), sources[2].clone()];
    session.dispatch(&private(true));
    assert!(playlist(&session).guest);
    assert_eq!(rows(), locals);
    session.dispatch(&private(false));
    assert!(!playlist(&session).guest);
    assert_eq!(rows(), sources);
    assert_eq!(session.snapshot().source.as_ref(), sources.first());
}

#[test]
fn mac_private_eof_restores_the_previous_occurrence_paused_even_for_the_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut queue = fixture(dir.path());
    queue.entries[3] = queue.entries[2].clone();
    let (session, engine) = session_at(dir.path());
    lock(&session.shared.state)
        .relaunch
        .closes_on_private_switch = true;
    open_queue(&session, &engine, &queue);
    let original = session.snapshot().source;
    session.dispatch(&private(true));
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(
        || playlist(&session).current_index == Some(queue.index + 1)
    ));
    report_loaded(&session, &engine);
    let key = original.as_ref().unwrap().to_item().history_key();
    assert!(wait_for(|| read_history(dir.path()).is_some()));
    let public = read_history(dir.path()).unwrap();
    let row = &public.files[&key];
    assert!(!row.finished);
    assert_eq!(row.position, 77.0);
    assert_eq!(session.snapshot().source, original);
    engine.publish(|state| state.playback.time_pos = Some(12.0), vec![]);
    assert!(wait_for(|| session.snapshot().time_pos == Some(12.0)));

    session.dispatch(&private(false));
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    assert_eq!(playlist(&session).current_index, Some(queue.index));
    assert!(!playlist(&session).guest);
    assert!(
        engine.forwarded().iter().rev().find_map(|cmd| match cmd {
            Command::Open { resume_from, .. } => Some(*resume_from),
            _ => None,
        }) == Some(Some(77.0))
    );
    report_loaded(&session, &engine);
    assert_eq!(session.snapshot().status, Status::Paused);
}

#[test]
fn mac_private_history_does_not_restore_an_explicitly_removed_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (session, engine, _) = private_local_at_37(root);
    session.dispatch(&private(true));
    let source = session.snapshot().source.unwrap();
    assert!(matches!(
        session.dispatch(&Command::History {
            action: HistoryAction::Remove {
                source: source.clone()
            },
        }),
        DispatchResult::History {
            result: HistoryActionResult::Done {}
        }
    ));
    session.dispatch(&private(false));
    report_position(&session, &engine, 95.0, false);
    let result = add_bookmark(&session);
    assert_eq!(
        result,
        crate::chapters::ChaptersActionResult::Suppressed {
            message: "Removed from history — reopen the file to save bookmarks".into(),
        }
    );
    session.dispatch(&Command::Close {});
    drop(session);
    assert!(
        !read_history(root)
            .unwrap()
            .files
            .contains_key(&source.to_item().history_key())
    );
}

#[test]
fn album_handoff_survives_private_quit_and_crash_without_guest_rows() {
    use serde_json::json;
    let id = |n: usize| format!("{n:032x}");
    let profile = "a".repeat(64);
    let album = json!({"profile":profile, "path":[id(1),id(2)], "songs":[id(5),id(3),id(4)],
        "index":1, "position":37.25, "parked":false, "canReturn":true});
    let park = |album| json!({"op":"park","album":album}).to_string();
    let read = json!({"op":"read","profile":profile}).to_string();
    for quit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (session, engine) = session_at(root);
        let files = fixture(root);
        open_queue(&session, &engine, &files);
        lock(&session.shared.state)
            .relaunch
            .closes_on_private_switch = true;
        let mut guest = album.clone();
        guest["songs"][0] = json!(id(99));
        for _ in 0..2 {
            assert_eq!(
                session
                    .album_handoff(park(album.clone()).as_bytes())
                    .as_deref(),
                Some("true")
            );
            session.dispatch(&private(true));
            session.dispatch(&Command::Close {});
            assert!(session.album_handoff(read.as_bytes()).is_none());
            assert!(
                session
                    .album_handoff(park(guest.clone()).as_bytes())
                    .is_none()
            );
            assert!(session.album_handoff(br#"{"op":"forget"}"#).is_none());
            session.dispatch(&private(false));
            let reply = session.album_handoff(read.as_bytes()).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
                album
            );
            assert!(wait_for(|| session.snapshot().status == Status::Opening));
            report_loaded(&session, &engine);
        }
        session.dispatch(&private(true));
        session.dispatch(&Command::Close {});
        if quit {
            session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            });
        }
        drop(session);
        let (session, _) = session_at(root);
        session.dispatch(&Command::RestoreQueue {});
        assert!(wait_for(
            || playlist(&session).current_index == Some(files.index)
        ));
        let other = json!({"op":"read","profile":"b".repeat(64)});
        assert!(
            session
                .album_handoff(other.to_string().as_bytes())
                .is_none()
        );
        let reply = session.album_handoff(read.as_bytes()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            album
        );
        session.dispatch(&private(true));
        session.dispatch(&Command::History {
            action: HistoryAction::Clear {},
        });
        session.dispatch(&private(false));
        assert!(session.album_handoff(read.as_bytes()).is_none());
        assert!(!root.join("album-resume.json").exists());
        session.dispatch(&resume(false));
        assert_eq!(
            session
                .album_handoff(park(album.clone()).as_bytes())
                .as_deref(),
            Some("false")
        );
        assert!(session.album_handoff(read.as_bytes()).is_some());
        assert!(!root.join("album-resume.json").exists());
        let mut bad = album.clone();
        bad["songs"][0] = json!("okpjellyfin://expired/Music.flac");
        assert!(session.album_handoff(park(bad).as_bytes()).is_none());
    }
}

#[test]
fn album_before_sign_in_only_a_parked_album_returns_with_video() {
    use serde_json::json;
    for parked in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let profile = "a".repeat(64);
        let album = json!({"profile":profile,"path":["1".repeat(32)],"songs":["2".repeat(32)],
            "index":0,"position":5.0,"parked":parked,"canReturn":false});
        let read = json!({"op":"read","profile":profile}).to_string();
        let park = json!({"op":"park","album":album}).to_string();
        let leave = br#"{"op":"leave_front"}"#;
        let (session, _) = session_at(root);
        session.album_handoff(park.as_bytes()).unwrap();
        drop(session);
        assert!(root.join("album-resume.json").exists());
        let (session, engine) = session_at(root);
        session.dispatch(&private(true));
        assert!(session.album_handoff(leave).is_none());
        session.dispatch(&private(false));
        let files = fixture(root);
        open_queue(&session, &engine, &files);
        assert_eq!(session.album_handoff(leave).unwrap(), parked.to_string());
        if !parked {
            session.dispatch(&Command::Close {});
            session.album_handoff(leave);
        }
        session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        drop(session);
        let (session, _) = session_at(root);
        session.dispatch(&Command::RestoreQueue {});
        if parked {
            assert!(wait_for(
                || playlist(&session).current_index == Some(files.index)
            ));
            assert_eq!(session.album_handoff(leave).as_deref(), Some("true"));
        }
        assert_eq!(session.album_handoff(read.as_bytes()).is_some(), parked);
        assert_eq!(root.join("album-resume.json").exists(), parked);
    }
}

#[test]
fn album_only_a_successful_change_of_profile_removes_the_document() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let album = json!({"profile":a,"path":["1".repeat(32)],"songs":["2".repeat(32)],
        "index":0,"position":5.0,"parked":false,"canReturn":false});
    let request = |op: &str, profile: &str| json!({"op":op,"profile":profile}).to_string();
    let (session, _) = session_at(root);
    session
        .album_handoff(json!({"op":"park","album":album}).to_string().as_bytes())
        .unwrap();
    drop(session);
    let (session, _) = session_at(root);
    assert!(
        session
            .album_handoff(request("read", &b).as_bytes())
            .is_none()
    );
    session
        .album_handoff(request("signed_in", &a).as_bytes())
        .unwrap();
    assert!(
        session
            .album_handoff(request("read", &a).as_bytes())
            .is_some()
    );
    assert!(root.join("album-resume.json").exists());
    session
        .album_handoff(request("signed_in", &b).as_bytes())
        .unwrap();
    assert!(!root.join("album-resume.json").exists());
    session.album_handoff(request("signed_in", &a).as_bytes());
    assert!(
        session
            .album_handoff(request("read", &a).as_bytes())
            .is_none()
    );
}
