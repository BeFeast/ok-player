use super::*;
use crate::commands::RegistryCommand;
use crate::video::VideoSettingsView;
use okp_core::app::Platform;
use okp_core::video_geometry::VideoAspect;
use okp_test_fixtures::unique_temp_dir;

fn profile(root: &Path) -> (Session, Arc<FakeState>) {
    let handle = Arc::new(FakeState::default());
    let mut session = Session::start(
        Box::new(FakeEngine(Arc::clone(&handle))),
        SessionHistory::open(&root.join("data")),
        Some(SettingsStore::open_at(root.join("settings.json"))),
    );
    session.commands = CommandRegistry::new(Platform::MacOs, &[]).unwrap().into();
    session.decoder_policy = DecoderPolicy::new(Platform::MacOs, None, &[]);
    (session, handle)
}

fn load(session: &Session, handle: &FakeState, path: &str, video: bool) {
    assert!(matches!(
        session.dispatch(&open(path)),
        DispatchResult::Accepted { .. }
    ));
    publish_loaded(handle, video);
    assert_eq!(session.snapshot().status, Status::Playing);
}

fn publish_loaded(handle: &FakeState, video: bool) {
    let video_dimensions = video.then_some(VideoDimensions {
        width: 960,
        height: 540,
    });
    handle.publish(
        |obs| {
            obs.video = video_dimensions;
            obs.playback.duration = Some(60.0);
            obs.playback.time_pos = Some(0.0);
        },
        vec![MpvEvent::FileLoaded { video_dimensions }],
    );
}

fn view(session: &Session) -> VideoSettingsView {
    match session.query(&Query::VideoSettings {}) {
        QueryResult::VideoSettings { settings } => settings,
        other => panic!("expected video settings, got {other:?}"),
    }
}

fn row(session: &Session, id: &str) -> RegistryCommand {
    let QueryResult::CommandRegistry { commands } = session.query(&Query::CommandRegistry {
        fullscreen: false,
        mini_player: false,
    }) else {
        panic!("expected registry");
    };
    commands.into_iter().find(|row| row.id == id).unwrap()
}

#[test]
fn video_geometry_restores_only_for_its_own_file_and_remembers_a_reset() {
    let root = unique_temp_dir("okp-video-geometry");
    let first = "/media/geometry.mkv";
    let second = "/media/fresh.mkv";
    let (session, engine) = profile(root.path());
    assert!(row(&session, "rotate-clockwise").available);
    assert!(!row(&session, "rotate-clockwise").enabled);
    assert!(matches!(
        session.dispatch(&invoke("rotate-clockwise")),
        DispatchResult::Rejected {
            reason: RejectReason::NoActiveMedia,
            ..
        }
    ));

    load(&session, &engine, first, true);
    assert!(!row(&session, "pan-right").enabled);
    for command in [
        "aspect-standard",
        "zoom-in",
        "pan-right",
        "rotate-clockwise",
        "fill-screen",
        "deinterlace",
    ] {
        assert_eq!(
            session.dispatch(&invoke(command)),
            DispatchResult::Applied {},
            "{command}"
        );
    }
    let expected = VideoTransform {
        aspect: VideoAspect::Standard,
        zoom: 1.25,
        pan_x: 0.1,
        rotation_degrees: 90,
        fill_screen: true,
        deinterlace: true,
        ..VideoTransform::default()
    };
    assert_eq!(lock(&engine.video_transforms).last(), Some(&expected));
    assert!(row(&session, "aspect-standard").checked);
    assert!(row(&session, "fill-screen").checked);

    load(&session, &engine, second, true);
    assert_eq!(
        lock(&engine.video_transforms).last(),
        Some(&VideoTransform::default())
    );
    assert!(row(&session, "aspect-auto").checked);
    assert!(!row(&session, "reset-video").enabled);
    load(&session, &engine, first, true);
    assert_eq!(lock(&engine.video_transforms).last(), Some(&expected));
    assert!(row(&session, "reset-video").enabled);
    assert_eq!(
        session.dispatch(&invoke("reset-video")),
        DispatchResult::Applied {}
    );
    assert!(!row(&session, "reset-video").enabled);

    drop(session);
    let (session, engine) = profile(root.path());
    load(&session, &engine, first, true);
    assert!(lock(&engine.video_transforms).is_empty());
    assert!(row(&session, "aspect-auto").checked);
    assert!(!row(&session, "reset-video").enabled);
}

#[test]
fn video_geometry_recovery_drops_the_previous_files_transform_on_failed_restore() {
    let root = unique_temp_dir("okp-video-geometry-recovery");
    let (session, engine) = profile(root.path());
    load(&session, &engine, "/media/rotated.mkv", true);
    assert_eq!(
        session.dispatch(&invoke("rotate-clockwise")),
        DispatchResult::Applied {}
    );

    assert!(matches!(
        session.dispatch(&open("/media/fresh.mkv")),
        DispatchResult::Accepted { .. }
    ));
    *lock(&engine.refuse_with) = Some("geometry reconfiguration failed".to_owned());
    publish_loaded(&engine, true);

    assert!(!row(&session, "reset-video").enabled);
    assert_eq!(
        lock(&engine.video_transforms).last(),
        Some(&VideoTransform::default())
    );
}

#[test]
fn video_preferences_apply_live_and_keep_foreign_settings() {
    let root = unique_temp_dir("okp-video-settings");
    let path = root.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"version":1,"video":{"gamma":12,"future_adjustment":44},"screenshots":{"format":"webp"}}"#,
    ).unwrap();
    let (session, engine) = profile(root.path());
    assert_eq!(
        *lock(&engine.picture_adjustments),
        [(PictureAdjustment::Gamma, 12.0)]
    );
    let hardware_off = Command::VideoSettings {
        edit: VideoSettingsEdit::SetHardwareDecode { enabled: false },
    };
    assert_eq!(session.dispatch(&hardware_off), DispatchResult::Applied {});
    assert_eq!(*lock(&engine.decoder_requests), ["no"]);
    load(&session, &engine, "/media/clip.mkv", true);
    engine.publish(
        |obs| {
            obs.video_decoder = Some("no".into());
            obs.video_transfer = Some("PQ / ST 2084".into());
        },
        vec![],
    );
    let settings = view(&session);
    assert_eq!(settings.requested_decoder, "no");
    assert_eq!(settings.effective_decoder.as_deref(), Some("no"));
    assert_eq!(
        settings.source_dynamic_range.as_deref(),
        Some("HDR (PQ / ST 2084)")
    );

    let set = |value| Command::VideoSettings {
        edit: VideoSettingsEdit::SetPictureAdjustment {
            adjustment: PictureAdjustment::Brightness,
            value,
        },
    };
    assert_eq!(session.dispatch(&set(140.0)), DispatchResult::Applied {});
    assert_eq!(view(&session).adjustments.brightness, 100.0);
    assert_eq!(
        lock(&engine.picture_adjustments).last(),
        Some(&(PictureAdjustment::Brightness, 100.0))
    );
    *lock(&engine.refuse_with) = Some("decoder restarting".into());
    assert!(matches!(
        session.dispatch(&set(0.0)),
        DispatchResult::Rejected { .. }
    ));
    assert_eq!(view(&session).adjustments.brightness, 100.0);
    assert_eq!(session.dispatch(&set(0.0)), DispatchResult::Applied {});
    assert_eq!(
        lock(&engine.picture_adjustments).last(),
        Some(&(PictureAdjustment::Brightness, 0.0))
    );
    assert_eq!(view(&session).adjustments.gamma, 12.0);
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(document["video"]["future_adjustment"], 44);
    assert_eq!(document["screenshots"]["format"], "webp");

    load(&session, &engine, "/media/song.flac", false);
    assert_eq!(view(&session).effective_decoder, None);
    assert_eq!(view(&session).source_dynamic_range, None);
    drop(session);
    let (session, engine) = profile(root.path());
    assert!(!view(&session).hardware_decode_enabled);
    assert_eq!(
        *lock(&engine.picture_adjustments),
        [(PictureAdjustment::Gamma, 12.0)]
    );
}

#[test]
fn video_settings_wire_documents_match_live_session() {
    let root = unique_temp_dir("okp-video-settings-wire");
    let (session, engine) = profile(root.path());
    let read_json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let adjustment = include_str!("../../../fixtures/video/command-set-picture-adjustment.json");
    assert_eq!(
        read_json(&session.dispatch_json(adjustment))["result"],
        serde_json::json!({"applied": {}})
    );
    load(&session, &engine, "/media/clip.mkv", true);
    engine.publish(
        |obs| {
            obs.video_decoder = Some("no".to_owned());
            obs.video_transfer = Some("BT.709".to_owned());
        },
        vec![],
    );
    let wire = session.query_json(include_str!(
        "../../../fixtures/video/query-video-settings.json"
    ));
    let expected = include_str!("../../../fixtures/video/query-reply-video-settings.json");
    assert_eq!(read_json(&wire), read_json(expected));
    let events = session.drain_events();
    assert!(events.contains(&Event::VideoSettingsChanged {}));
    let document = EventBatch {
        schema_version: SCHEMA_VERSION,
        events: vec![Event::VideoSettingsChanged {}],
    };
    assert_eq!(
        serde_json::to_value(document).unwrap(),
        read_json(include_str!(
            "../../../fixtures/video/events-video-settings.json"
        ))
    );
    let decoder = include_str!("../../../fixtures/video/command-set-hardware-decode.json");
    assert_eq!(
        read_json(&session.dispatch_json(decoder))["result"],
        serde_json::json!({"applied": {}})
    );
    assert!(!view(&session).hardware_decode_enabled);
}
