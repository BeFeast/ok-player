use super::*;
use crate::protocol::AudioSettingsView;
use okp_core::settings_store::AudioSettingsEdit;
use okp_mpv::AudioDevice;

fn audio(session: &Session) -> AudioSettingsView {
    let QueryResult::AudioSettings { audio } = session.query(&Query::AudioSettings {}) else {
        panic!("audio settings query must return audio settings");
    };
    audio
}

fn emit_devices(handle: &FakeState, selected: &str, ids: &[&str]) {
    handle.publish(
        |observation| {
            observation.audio_output.device = Some(selected.into());
            observation.audio_output.devices = ids
                .iter()
                .map(|id| AudioDevice {
                    name: (*id).into(),
                    label: (*id).into(),
                    selected: *id == selected,
                })
                .collect();
        },
        vec![],
    );
}

#[test]
fn unavailable_device_retains_previous_route_and_preference_and_hotplug_restores_it() {
    let root = okp_test_fixtures::unique_temp_dir("okp-audio-device");
    let path = root.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"version":1,"audio":{"extension":5},"subtitles":{"scale":1.5},"future":true}"#,
    )
    .unwrap();
    let handle = Arc::new(FakeState::default());
    let engine = Box::new(FakeEngine(Arc::clone(&handle)));
    let session = Session::start(
        engine,
        SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
        Some(SettingsStore::open_at(path.clone())),
    );
    let choose = |device: &str| {
        session.dispatch(&Command::AudioSettings {
            action: AudioSettingsAction::SetDevice {
                device: device.into(),
            },
        })
    };
    emit_devices(&handle, "auto", &["auto", "usb", "speakers"]);
    assert_eq!(choose("usb"), DispatchResult::Applied {});
    emit_devices(&handle, "usb", &["auto", "usb", "speakers"]);
    assert_eq!(audio(&session).selected_device.as_deref(), Some("usb"));

    assert!(matches!(
        choose("vanished"),
        DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            ..
        }
    ));
    *lock(&handle.audio_refuse) = Some("route refused".into());
    assert!(matches!(
        choose("speakers"),
        DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            ..
        }
    ));
    assert_eq!(audio(&session).selected_device.as_deref(), Some("usb"));
    assert_eq!(audio(&session).preferred_device, "usb");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        saved,
        serde_json::json!({
            "version":1,"audio":{"device":"usb","extension":5},"subtitles":{"scale":1.5},"future":true
        })
    );

    emit_devices(&handle, "usb", &["auto", "speakers"]);
    let unplugged = audio(&session);
    assert!(unplugged.device_problem.is_some());
    emit_devices(&handle, "auto", &["auto", "speakers"]);
    assert_eq!(audio(&session).selected_device.as_deref(), Some("auto"));
    emit_devices(&handle, "auto", &["auto", "usb", "speakers"]);
    assert_eq!(audio(&session).preferred_device, "usb");
    emit_devices(&handle, "usb", &["auto", "usb", "speakers"]);
    assert_eq!(audio(&session).selected_device.as_deref(), Some("usb"));
    assert_eq!(audio(&session).device_problem, None);
    assert_eq!(
        *lock(&handle.audio_edits),
        ["usb", "speakers", "usb", "auto", "usb"]
            .map(|device| AudioSettingsEdit::Device(device.into()))
    );
}

#[test]
fn audio_settings_save_failure_restores_an_already_applied_live_value() {
    let root = okp_test_fixtures::unique_temp_dir("okp-audio-device");
    let path = root.path().join("settings.json");
    let handle = Arc::new(FakeState::default());
    let engine = Box::new(FakeEngine(Arc::clone(&handle)));
    let session = Session::start(
        engine,
        SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
        Some(SettingsStore::open_at(path.clone())),
    );
    std::fs::create_dir(&path).unwrap();
    let result = session.dispatch(&Command::AudioSettings {
        action: AudioSettingsAction::SetNormalization { enabled: true },
    });
    assert!(matches!(
        result,
        DispatchResult::Rejected {
            reason: RejectReason::Unavailable,
            ..
        }
    ));
    assert_eq!(
        *lock(&handle.audio_edits),
        [
            AudioSettingsEdit::Normalization(true),
            AudioSettingsEdit::Normalization(false),
        ]
    );
}
