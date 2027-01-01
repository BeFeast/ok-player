//! Audio settings through the shared session and the real libmpv property pump.

mod common;

use common::{
    WAIT_LIMIT, engine_lock, headless_config, tone_fixture, write_media_fixture, write_tone,
};
use okp_session::Session;
use okp_session::protocol::{
    AudioSettingsAction, AudioSettingsView, Command, DispatchResult, MediaSource, Query,
    QueryResult, SourceKind, Status,
};
use okp_test_fixtures::unique_temp_dir;
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Instant;

fn wakeups(session: &Session) -> Receiver<()> {
    let (send, receive) = sync_channel(1);
    session.set_wakeup(Some(Box::new(move || {
        let _ = send.try_send(());
    })));
    receive
}

fn wait_for(session: &Session, wakeups: &Receiver<()>, ready: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        session.drain_events();
        if ready() {
            return true;
        }
        if wakeups
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_err()
        {
            return ready();
        }
        if Instant::now() >= deadline {
            return ready();
        }
    }
}

fn audio_state(session: &Session) -> String {
    let snapshot = session.snapshot();
    format!(
        "audio={:?}, status={:?}, time_pos={:?}, duration={:?}, end_reason={:?}, presented={}",
        audio(session),
        snapshot.status,
        snapshot.time_pos,
        snapshot.duration,
        snapshot.end_reason,
        snapshot.presented,
    )
}

fn audio(session: &Session) -> AudioSettingsView {
    let QueryResult::AudioSettings { audio } = session.query(&Query::AudioSettings {}) else {
        panic!("audio settings query must return audio settings");
    };
    audio
}

fn edit(session: &Session, action: AudioSettingsAction) {
    assert_eq!(
        session.dispatch(&Command::AudioSettings {
            action: action.clone()
        }),
        DispatchResult::Applied {},
        "{action:?}"
    );
}

fn open(session: &Session, wakeups: &Receiver<()>, path: &Path) {
    let location = path.to_string_lossy().into_owned();
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: location.clone(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(session, wakeups, || {
        let snapshot = session.snapshot();
        snapshot.status == Status::Paused
            && snapshot
                .source
                .is_some_and(|source| source.location == location)
            && audio(session).delay.is_some()
    }));
}

#[test]
fn audio_delay_resets_between_files_and_restores_after_relaunch() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-audio-delay");
    let first = write_media_fixture(root.path());
    let second = tone_fixture(root.path());
    let config = headless_config(root.path());
    {
        let session = Session::new(&config).unwrap();
        let wakeups = wakeups(&session);
        open(&session, &wakeups, &first);
        edit(&session, AudioSettingsAction::SetDelay { seconds: -0.125 });
        assert!(wait_for(&session, &wakeups, || audio(&session).delay == Some(-0.125)));
        assert_eq!(session.snapshot().subtitle_delay, 0.0);
        open(&session, &wakeups, &second);
        assert!(wait_for(&session, &wakeups, || audio(&session).delay == Some(0.0)));
        open(&session, &wakeups, &first);
        assert!(
            wait_for(&session, &wakeups, || audio(&session).delay == Some(-0.125)),
            "the first file lost its delay"
        );
    }
    let session = Session::new(&config).unwrap();
    let wakeups = wakeups(&session);
    open(&session, &wakeups, &first);
    assert!(
        wait_for(&session, &wakeups, || audio(&session).delay == Some(-0.125)),
        "the remembered delay did not survive relaunch"
    );
}

#[test]
fn live_audio_settings_are_read_back_and_reapplied_from_the_profile() {
    check_live_audio_settings(true);
}

#[test]
fn live_audio_settings_downmix_first() {
    check_live_audio_settings(false);
}

fn check_live_audio_settings(normalization_first: bool) {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-audio-settings");
    let media = tone_fixture(root.path());
    // Leave audio for dynaudnorm after libmpv has buffered the paused start.
    write_tone(&media, 30);
    let config = headless_config(root.path());
    {
        let session = Session::new(&config).unwrap();
        let wakeups = wakeups(&session);
        open(&session, &wakeups, &media);
        assert!(wait_for(&session, &wakeups, || {
            let view = audio(&session);
            view.normalization == Some(false) && view.output_channels == Some(1)
        }));
        let normalization = AudioSettingsAction::SetNormalization { enabled: true };
        let downmix = AudioSettingsAction::SetDownmix { enabled: true };
        if normalization_first {
            edit(&session, normalization);
            edit(&session, downmix);
        } else {
            edit(&session, downmix);
            assert!(
                wait_for(&session, &wakeups, || {
                    let view = audio(&session);
                    view.downmix == Some(true) && view.output_channels == Some(2)
                }),
                "after downmix: {}",
                audio_state(&session)
            );
            edit(&session, normalization);
        }
        edit(
            &session,
            AudioSettingsAction::SetLanguage {
                language: " JPN ".into(),
            },
        );
        assert!(
            wait_for(&session, &wakeups, || {
                let view = audio(&session);
                view.normalization == Some(true)
                    && view.downmix == Some(true)
                    && view.output_channels == Some(2)
            }),
            "after live edits: {}",
            audio_state(&session)
        );
        assert_eq!(audio(&session).preferred_language, "jpn");
    }
    let session = Session::new(&config).unwrap();
    let wakeups = wakeups(&session);
    open(&session, &wakeups, &media);
    assert!(
        wait_for(&session, &wakeups, || {
            let view = audio(&session);
            view.normalization == Some(true)
                && view.downmix == Some(true)
                && view.output_channels == Some(2)
                && view.preferred_language == "jpn"
        }),
        "after reopen: {}",
        audio_state(&session)
    );
    edit(
        &session,
        AudioSettingsAction::SetNormalization { enabled: false },
    );
    edit(&session, AudioSettingsAction::SetDownmix { enabled: false });
    assert!(wait_for(&session, &wakeups, || {
        let view = audio(&session);
        view.normalization == Some(false) && view.downmix == Some(false)
    }));
}
