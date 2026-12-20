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
