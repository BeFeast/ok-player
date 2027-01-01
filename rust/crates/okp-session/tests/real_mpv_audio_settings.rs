//! Audio settings through the shared session and the real libmpv property pump.

mod common;

use common::{
    engine_lock, headless_config, tone_fixture, wait_for, write_media_fixture, write_tone,
};
use okp_session::Session;
use okp_session::protocol::{
    AudioSettingsAction, AudioSettingsView, Command, DispatchResult, MediaSource, Query,
    QueryResult, SourceKind, Status,
};
use okp_test_fixtures::unique_temp_dir;
use std::path::Path;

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

fn open(session: &Session, path: &Path) {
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
    assert!(wait_for(|| {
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
        open(&session, &first);
        edit(&session, AudioSettingsAction::SetDelay { seconds: -0.125 });
        assert!(wait_for(|| audio(&session).delay == Some(-0.125)));
        assert_eq!(session.snapshot().subtitle_delay, 0.0);
        open(&session, &second);
        assert!(wait_for(|| audio(&session).delay == Some(0.0)));
        open(&session, &first);
        assert!(
            wait_for(|| audio(&session).delay == Some(-0.125)),
            "the first file lost its delay"
        );
    }
    let session = Session::new(&config).unwrap();
    open(&session, &first);
    assert!(
        wait_for(|| audio(&session).delay == Some(-0.125)),
        "the remembered delay did not survive relaunch"
    );
}

#[test]
fn live_audio_settings_are_read_back_and_reapplied_from_the_profile() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-audio-settings");
    let media = tone_fixture(root.path());
    // Leave audio for dynaudnorm after libmpv has buffered the paused start.
    write_tone(&media, 30);
    let config = headless_config(root.path());
    {
        let session = Session::new(&config).unwrap();
        open(&session, &media);
        assert!(wait_for(|| {
            let view = audio(&session);
            view.normalization == Some(false) && view.output_channels == Some(1)
        }));
        edit(&session, AudioSettingsAction::SetDownmix { enabled: true });
        assert!(wait_for(|| {
            let view = audio(&session);
            view.downmix == Some(true) && view.output_channels == Some(2)
        }));
        edit(
            &session,
            AudioSettingsAction::SetNormalization { enabled: true },
        );
        edit(
            &session,
            AudioSettingsAction::SetLanguage {
                language: " JPN ".into(),
            },
        );
        assert!(
            wait_for(|| {
                let view = audio(&session);
                view.normalization == Some(true)
                    && view.downmix == Some(true)
                    && view.output_channels == Some(2)
            }),
            "{:?}",
            audio(&session)
        );
        assert_eq!(audio(&session).preferred_language, "jpn");
    }
    let session = Session::new(&config).unwrap();
    open(&session, &media);
    assert!(
        wait_for(|| {
            let view = audio(&session);
            view.normalization == Some(true)
                && view.downmix == Some(true)
                && view.output_channels == Some(2)
                && view.preferred_language == "jpn"
        }),
        "{:?}",
        audio(&session)
    );
    edit(
        &session,
        AudioSettingsAction::SetNormalization { enabled: false },
    );
    edit(&session, AudioSettingsAction::SetDownmix { enabled: false });
    assert!(wait_for(|| {
        let view = audio(&session);
        view.normalization == Some(false) && view.downmix == Some(false)
    }));
}
