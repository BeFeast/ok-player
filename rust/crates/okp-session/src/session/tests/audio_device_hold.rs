//! The audio device hold through the session (#1187): mpv's CoreAudio output
//! stops and restarts its device on every seek unless the engine holds it, and
//! a held device must not stay running while playback is paused.
use super::*;

fn holds(engine: &FakeState) -> Vec<(bool, usize)> {
    lock(&engine.device_holds).clone()
}

fn playing(session: &Session, engine: &FakeState) {
    let _ = session.dispatch(&open("/media/song.flac"));
    loaded(engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    restarted(engine);
    publish_and_settle(engine, |observation| observation.playback.paused = false);
}

#[test]
fn an_open_that_plays_takes_the_hold_before_it_is_forwarded() {
    let (session, engine) = fake_session();
    let _ = session.dispatch(&open("/media/song.flac"));
    assert_eq!(holds(&engine), [(true, 0)]);
}

#[test]
fn a_seek_while_playing_keeps_the_device_held() {
    let (session, engine) = fake_session();
    playing(&session, &engine);
    let DispatchResult::Accepted { .. } = session.dispatch(&Command::Seek {
        seconds: 42.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    }) else {
        panic!("seek rejected")
    };
    publish_and_settle(&engine, |observation| {
        observation.playback.time_pos = Some(42.0);
    });
    assert!(
        !holds(&engine).is_empty() && holds(&engine).iter().all(|(held, _)| *held),
        "a seek while playing must not release the device: {:?}",
        holds(&engine)
    );
}

#[test]
fn a_pause_releases_the_device_and_a_resume_takes_it_back_before_it_is_forwarded() {
    let (session, engine) = fake_session();
    playing(&session, &engine);

    let _ = session.dispatch(&Command::SetPaused { paused: true });
    publish_and_settle(&engine, |observation| observation.playback.paused = true);
    assert_eq!(session.snapshot().status, Status::Paused);
    assert_eq!(
        holds(&engine).last().map(|(held, _)| *held),
        Some(false),
        "a settled pause releases the device"
    );

    let before = lock(&engine.forwarded).len();
    let DispatchResult::Accepted { .. } = session.dispatch(&Command::TogglePause {}) else {
        panic!("resume rejected")
    };
    let resume_at = engine
        .forwarded()
        .iter()
        .skip(before)
        .position(|command| matches!(command, Command::SetPaused { paused: false }))
        .map(|offset| before + offset)
        .expect("the resume reaches the engine");
    let (held, forwarded) = *holds(&engine).last().expect("the resume takes the hold");
    assert!(held);
    assert!(
        forwarded <= resume_at,
        "the hold is taken before the resume is forwarded ({forwarded} > {resume_at})"
    );

    // A report from before the resume landed must not release it again.
    publish_and_settle(&engine, |observation| observation.playback.paused = false);
    assert_eq!(holds(&engine).last().map(|(held, _)| *held), Some(true));
}

#[test]
fn a_pause_from_the_engine_itself_releases_the_device() {
    let (session, engine) = fake_session();
    playing(&session, &engine);
    // End of file with keep-open, or a media key, pauses without a request.
    publish_and_settle(&engine, |observation| observation.playback.paused = true);
    assert_eq!(holds(&engine).last().map(|(held, _)| *held), Some(false));
}

/// The engine has its first picture after an open or a seek.
fn restarted(engine: &FakeState) {
    engine.publish(
        |observation| observation.seeking = false,
        vec![MpvEvent::PlaybackRestart { path: None }],
    );
}

/// What the engine got since `from`, the holds and the commands in their order.
fn order(engine: &FakeState, from: usize) -> Vec<String> {
    let forwarded = engine.forwarded();
    let mut all: Vec<String> = Vec::new();
    for (at, command) in forwarded.iter().enumerate().skip(from) {
        let before = holds(engine).into_iter().filter(|(_, index)| *index == at);
        all.extend(before.map(|(held, _)| format!("reopen {held}")));
        all.push(match command {
            Command::SetPaused { paused: false } => "play".to_owned(),
            Command::SetPaused { paused: true } => "pause".to_owned(),
            Command::Seek { .. } => "seek".to_owned(),
            other => format!("{other:?}"),
        });
    }
    let after = holds(engine)
        .into_iter()
        .filter(|(_, index)| *index == forwarded.len());
    all.extend(after.map(|(held, _)| format!("reopen {held}")));
    all
}

/// A film that the player brings back, and the engine has not loaded yet.
fn opening() -> (tempfile::TempDir, Session, Arc<FakeState>) {
    let dir = tempfile::tempdir().unwrap();
    let film = dir.path().join("film.mkv");
    std::fs::write(&film, b"media").unwrap();
    let queue = okp_core::queue_resume::ResumeQueue {
        entries: vec![okp_core::queue_resume::Entry::Local(film)],
        index: 0,
        position: 64.0,
        playback: None,
    };
    okp_core::queue_resume::save(dir.path(), &queue).unwrap();
    let engine = Arc::new(FakeState::default());
    let session = Session::start(
        Box::new(FakeEngine(Arc::clone(&engine))),
        SessionHistory::open(&dir.path().join("data")),
        Some(SettingsStore::open_at(dir.path().join("settings.json"))),
    );
    session.dispatch(&Command::RestoreQueue {});
    assert!(wait_for(|| session.snapshot().status == Status::Opening));
    (dir, session, engine)
}

/// The film of `opening`, loaded and paused, and its first picture is not there yet.
fn comes_back(session: &Session, engine: &FakeState) {
    loaded(engine, 180.0);
    publish_and_settle(engine, |observation| {
        observation.playback.paused = true;
        observation.playback.time_pos = Some(64.0);
        observation.seeking = true;
    });
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    assert_eq!(holds(engine), []);
}

fn brought_back() -> (tempfile::TempDir, Session, Arc<FakeState>) {
    let (dir, session, engine) = opening();
    comes_back(&session, &engine);
    (dir, session, engine)
}

#[test]
fn a_play_before_the_film_is_open_is_refused_and_not_kept_for_later() {
    let (_dir, session, engine) = opening();
    let from = engine.forwarded().len();
    for play in [
        Command::SetPaused { paused: false },
        Command::TogglePause {},
    ] {
        let DispatchResult::Rejected { reason, .. } = session.dispatch(&play) else {
            panic!("{play:?} was taken")
        };
        assert_eq!(reason, RejectReason::NoActiveMedia);
        assert_eq!(session.snapshot().status, Status::Opening);
    }
    comes_back(&session, &engine);
    restarted(&engine);
    publish_and_settle(&engine, |_| {});
    assert_eq!(session.snapshot().status, Status::Paused);
    let plays = order(&engine, from).iter().any(|step| step == "play");
    assert!(!plays, "the refused Play came later");
}

fn seek_to(session: &Session, seconds: f64) {
    let result = session.dispatch(&Command::Seek {
        seconds,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert!(matches!(result, DispatchResult::Accepted { .. }));
}

#[test]
fn an_early_play_reaches_the_engine_at_once_and_the_output_is_left_alone_until_the_picture() {
    let (_dir, session, engine) = brought_back();
    let from = engine.forwarded().len();
    // Opening the output anew here leaves libmpv without one for ever (#1984).
    let _ = session.dispatch(&Command::SetPaused { paused: false });
    publish_and_settle(&engine, |observation| observation.playback.paused = false);
    assert_eq!(order(&engine, from), ["play"]);

    restarted(&engine);
    assert!(wait_for(|| order(&engine, from) == ["play", "reopen true"]));
}

#[test]
fn play_right_after_a_seek_on_pause_leaves_the_output_alone_until_the_picture() {
    let (_dir, session, engine) = brought_back();
    let from = engine.forwarded().len();
    restarted(&engine);
    publish_and_settle(&engine, |observation| observation.seeking = false);
    seek_to(&session, 90.0);
    let _ = session.dispatch(&Command::SetPaused { paused: false });
    publish_and_settle(&engine, |observation| {
        observation.playback.paused = false;
        observation.seeking = true;
    });
    assert!(!order(&engine, from + 1).contains(&"reopen true".to_owned()));
    restarted(&engine);
    assert!(wait_for(|| order(&engine, from + 1)
        .last()
        .map(String::as_str)
        == Some("reopen true")));
}

#[test]
fn a_pause_right_after_a_seek_releases_the_output_only_with_the_picture() {
    let (session, engine) = fake_session();
    playing(&session, &engine);
    let from = engine.forwarded().len();
    seek_to(&session, 90.0);
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    publish_and_settle(&engine, |observation| {
        observation.playback.paused = true;
        observation.seeking = true;
    });
    assert_eq!(order(&engine, from), ["seek", "pause"]);
    restarted(&engine);
    assert!(wait_for(
        || order(&engine, from) == ["seek", "pause", "reopen false"]
    ));
}

#[test]
fn play_pause_and_play_before_the_picture_leave_the_output_alone() {
    let (_dir, session, engine) = brought_back();
    let from = engine.forwarded().len();
    for paused in [false, true, false] {
        let _ = session.dispatch(&Command::SetPaused { paused });
        publish_and_settle(&engine, |observation| observation.playback.paused = paused);
    }
    assert_eq!(order(&engine, from), ["play", "pause", "play"]);
    restarted(&engine);
    assert!(wait_for(
        || order(&engine, from) == ["play", "pause", "play", "reopen true"]
    ));
}

#[test]
fn a_file_that_never_opens_leaves_nothing_behind_for_the_next_one() {
    let (_dir, session, engine) = brought_back();
    let _ = session.dispatch(&Command::SetPaused { paused: false });
    // The next one opens paused: nothing of the first may open its output.
    let from = engine.forwarded().len();
    let _ = session.dispatch(&open("/media/other.mkv"));
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    loaded(&engine, 90.0);
    publish_and_settle(&engine, |observation| {
        observation.playback.paused = true;
        observation.playback.time_pos = Some(0.0);
        observation.seeking = false;
    });
    restarted(&engine);
    publish_and_settle(&engine, |_| {});
    let seen = order(&engine, from);
    assert_ne!(
        seen.last().map(String::as_str),
        Some("reopen true"),
        "{seen:?}"
    );
}

#[test]
fn a_seek_that_the_engine_refuses_does_not_keep_the_device_of_a_paused_player() {
    let (session, engine) = fake_session();
    playing(&session, &engine);
    restarted(&engine);
    *lock(&engine.refuse_with) = Some("not seekable".to_owned());
    let _ = session.dispatch(&Command::Seek {
        seconds: 90.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    publish_and_settle(&engine, |observation| observation.playback.paused = true);
    assert_eq!(holds(&engine).last().map(|(held, _)| *held), Some(false));
}
