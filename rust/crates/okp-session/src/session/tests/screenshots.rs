//! Fake-engine tests for M19 screenshots, clipboard frame copy, and settings.

use super::*;
use crate::protocol::{
    Command, DispatchResult, Event, HistoryAction, Query, QueryResult, ScreenshotAction,
    ScreenshotActionResult, ScreenshotEvent,
};
use okp_core::screenshot::ScreenshotMode;
use okp_core::settings::ScreenshotFormat;
use okp_core::settings_store::SettingsStore;
use okp_mpv::{RawScreenshot, VideoDimensions};
use okp_test_fixtures::unique_temp_dir;
use std::fs;
use std::path::PathBuf;

fn sample_raw_frame(b: u8, g: u8, r: u8) -> RawScreenshot {
    let width = 8u32;
    let height = 4u32;
    let stride = (width as usize) * 4 + 8;
    let mut bgr0 = vec![0u8; stride * (height as usize)];
    for y in 0..(height as usize) {
        for x in 0..(width as usize) {
            let offset = y * stride + x * 4;
            bgr0[offset] = b;
            bgr0[offset + 1] = g;
            bgr0[offset + 2] = r;
            bgr0[offset + 3] = 0xff;
        }
    }
    RawScreenshot {
        width,
        height,
        stride,
        bgr0,
    }
}

fn session_with_profile(root: &Path) -> (Session, Arc<FakeState>) {
    let state = Arc::new(FakeState::default());
    lock(&state.observation).playback.volume = Some(100.0);
    let settings = SettingsStore::open_at(root.join("config/settings.json"));
    let history = SessionHistory::with_store(crate::history::HistoryStore::in_memory());
    let session = Session::start_with_cache(
        Box::new(FakeEngine(Arc::clone(&state))),
        history,
        Some(settings),
        Some(root.join("cache")),
    );
    (session, state)
}

fn load_video(session: &Session, engine: &FakeState, path: &str, position: f64) {
    assert!(matches!(
        session.dispatch(&open(path)),
        DispatchResult::Accepted { .. }
    ));
    engine.publish(
        |obs| {
            obs.playback.paused = true;
            obs.playback.time_pos = Some(position);
            obs.playback.duration = Some(20.0);
            obs.playback.seekable = Some(true);
            obs.video = Some(VideoDimensions {
                width: 640,
                height: 360,
            });
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: Some(VideoDimensions {
                width: 640,
                height: 360,
            }),
        }],
    );
    assert!(wait_for(|| {
        let snap = session.snapshot();
        snap.status == Status::Paused && snap.video.is_some()
    }));
}

fn drain_screenshot_events(session: &Session, collected: &mut Vec<ScreenshotEvent>) {
    for event in session.drain_events() {
        if let Event::Screenshot { event } = event {
            collected.push(event);
        }
    }
}

#[test]
fn idle_and_audio_only_sources_refuse_screenshot_capture_honestly() {
    let root = unique_temp_dir("okp-session-screenshot-idle");
    let (session, engine) = session_with_profile(root.path());

    for action in [
        ScreenshotAction::SaveClean {},
        ScreenshotAction::SaveWithSubtitles {},
        ScreenshotAction::CopyFrame {},
    ] {
        assert_eq!(
            session.dispatch(&Command::Screenshot { action }),
            DispatchResult::Screenshot {
                result: ScreenshotActionResult::Unavailable {
                    message: "Open media first".to_owned(),
                },
            }
        );
    }

    // Audio-only file has no video geometry.
    let _ = session.dispatch(&open("/media/song.mp3"));
    engine.publish(
        |obs| {
            obs.playback.paused = false;
            obs.playback.duration = Some(120.0);
            obs.video = None;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert_eq!(
        session.dispatch(&Command::Screenshot {
            action: ScreenshotAction::SaveClean {},
        }),
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Unavailable {
                message: "No video frame to capture".to_owned(),
            },
        }
    );
}

#[test]
fn saved_clean_and_subtitled_captures_use_configured_settings_and_publish_only_after_write() {
    let root = unique_temp_dir("okp-session-screenshot-save");
    let captures = root.path().join("captures");
    let (session, engine) = session_with_profile(root.path());
    load_video(&session, &engine, "/media/Movie Clip.mkv", 4.0);

    // Configure JPEG + custom folder via Settings command.
    let updated = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: Some(ScreenshotFormat::Jpeg),
            directory: Some(captures.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    match updated {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Done { settings },
        } => {
            assert_eq!(settings.format, ScreenshotFormat::Jpeg);
            assert_eq!(
                settings.configured_directory.as_deref(),
                Some(captures.to_string_lossy().as_ref())
            );
            assert!(settings.can_reset_directory);
        }
        other => panic!("unexpected settings reply: {other:?}"),
    }

    // Save clean frame.
    let clean_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started clean capture: {other:?}"),
    };

    assert!(wait_for(|| lock(&engine.screenshots).len() == 1));
    let (clean_subs, seen_id) = lock(&engine.screenshots)[0];
    assert_eq!(seen_id, clean_req);
    assert!(!clean_subs, "clean capture must request video mode");

    // No Saved event before libmpv replies with raw pixels.
    let mut events = Vec::new();
    drain_screenshot_events(&session, &mut events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ScreenshotEvent::CaptureDispatched { request_id } if *request_id == clean_req))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ScreenshotEvent::Saved { .. }))
    );

    engine.publish(
        |_| {},
        vec![MpvEvent::ScreenshotRawReply {
            request_id: clean_req,
            frame: sample_raw_frame(0x10, 0x40, 0xc0),
        }],
    );

    assert!(wait_for(|| {
        drain_screenshot_events(&session, &mut events);
        events.iter().any(
            |e| matches!(e, ScreenshotEvent::Saved { request_id, .. } if *request_id == clean_req),
        )
    }));
    let saved_clean_path = events
        .iter()
        .find_map(|e| match e {
            ScreenshotEvent::Saved {
                request_id,
                path,
                mode,
                format,
                ..
            } if *request_id == clean_req => {
                assert_eq!(*mode, ScreenshotMode::Clean);
                assert_eq!(*format, ScreenshotFormat::Jpeg);
                Some(PathBuf::from(path))
            }
            _ => None,
        })
        .expect("clean saved event");
    assert_eq!(saved_clean_path.parent(), Some(captures.as_path()));
    assert_eq!(
        saved_clean_path.extension().and_then(|e| e.to_str()),
        Some("jpg")
    );
    let clean_bytes = fs::read(&saved_clean_path).unwrap();
    assert!(
        clean_bytes.starts_with(&[0xFF, 0xD8]),
        "encoded output must be valid JPEG"
    );

    // Save subtitled frame.
    let sub_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveWithSubtitles {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started subtitled capture: {other:?}"),
    };
    assert!(wait_for(|| lock(&engine.screenshots).len() == 2));
    let (sub_flag, sub_seen_id) = lock(&engine.screenshots)[1];
    assert_eq!(sub_seen_id, sub_req);
    assert!(sub_flag, "subtitled capture must request subtitles mode");

    engine.publish(
        |_| {},
        vec![MpvEvent::ScreenshotRawReply {
            request_id: sub_req,
            frame: sample_raw_frame(0xe0, 0xe0, 0xe0),
        }],
    );
    assert!(wait_for(|| {
        drain_screenshot_events(&session, &mut events);
        events.iter().any(
            |e| matches!(e, ScreenshotEvent::Saved { request_id, .. } if *request_id == sub_req),
        )
    }));
    let saved_sub_path = events
        .iter()
        .find_map(|e| match e {
            ScreenshotEvent::Saved {
                request_id,
                path,
                mode: ScreenshotMode::WithSubtitles,
                format: ScreenshotFormat::Jpeg,
                ..
            } if *request_id == sub_req => Some(PathBuf::from(path)),
            _ => None,
        })
        .expect("subtitled saved event");
    assert!(
        fs::read(&saved_sub_path)
            .unwrap()
            .starts_with(&[0xFF, 0xD8])
    );
    assert_ne!(fs::read(&saved_sub_path).unwrap(), clean_bytes);
}

#[test]
fn clipboard_capture_cleans_temp_file_on_consume_and_private_session_writes_no_history() {
    let root = unique_temp_dir("okp-session-screenshot-clipboard");
    let (session, engine) = session_with_profile(root.path());

    // Turn Private Session on.
    let _ = session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    load_video(&session, &engine, "/media/private-clip.mkv", 2.0);

    let clip_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::CopyFrame {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started clipboard capture: {other:?}"),
    };

    assert!(wait_for(|| lock(&engine.screenshots).len() == 1));
    let (include_subtitles, _) = lock(&engine.screenshots)[0];
    assert!(!include_subtitles, "copy frame captures clean video");
    engine.publish(
        |_| {},
        vec![MpvEvent::ScreenshotRawReply {
            request_id: clip_req,
            frame: sample_raw_frame(0x20, 0x80, 0xf0),
        }],
    );

    let mut events = Vec::new();
    assert!(wait_for(|| {
        drain_screenshot_events(&session, &mut events);
        events.iter().any(|e| {
            matches!(e, ScreenshotEvent::ClipboardReady { request_id, .. } if *request_id == clip_req)
        })
    }));
    let temp_path = events
        .iter()
        .find_map(|e| match e {
            ScreenshotEvent::ClipboardReady {
                request_id, path, ..
            } if *request_id == clip_req => Some(PathBuf::from(path)),
            _ => None,
        })
        .expect("clipboard ready path");
    assert_eq!(temp_path.extension().and_then(|e| e.to_str()), Some("png"));
    assert!(
        temp_path.exists(),
        "temp file stays until shell consumes it"
    );
    assert!(
        fs::read(&temp_path)
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n"),
        "clipboard staged file must be valid PNG"
    );

    // Shell consumes clipboard file -> deleted immediately.
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::ConsumeClipboard {
            request_id: clip_req,
        },
    });
    assert!(
        !temp_path.exists(),
        "ConsumeClipboard must delete the staged clipboard PNG"
    );

    // A private session hides the history, so look at it once it is public again.
    let _ = session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: false },
    });
    let _ = session.dispatch(&Command::Close {});
    assert_eq!(lock(&session.shared.state).history.store().entry_count(), 0);
}

#[test]
fn unwritable_destination_and_engine_error_fail_explicitly_without_false_success() {
    let root = unique_temp_dir("okp-session-screenshot-errors");
    let blocked = root.path().join("file-not-folder");
    fs::write(&blocked, b"blocker").unwrap();
    let (session, engine) = session_with_profile(root.path());
    load_video(&session, &engine, "/media/clip.mkv", 3.0);

    // Point settings to a file instead of a directory.
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: None,
            directory: Some(blocked.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    let blocked_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started capture: {other:?}"),
    };

    let mut events = Vec::new();
    assert!(wait_for(|| {
        drain_screenshot_events(&session, &mut events);
        events
            .iter()
            .any(|e| matches!(e, ScreenshotEvent::Failed { request_id, .. } if *request_id == blocked_req))
    }));
    assert!(
        lock(&engine.screenshots).is_empty(),
        "unwritable destination must fail during prepare before libmpv runs"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ScreenshotEvent::Saved { .. }))
    );

    // Now configure a valid directory and simulate a libmpv error reply.
    let valid_dir = root.path().join("valid");
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: None,
            directory: Some(valid_dir.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    let err_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started capture: {other:?}"),
    };
    assert!(wait_for(|| lock(&engine.screenshots).len() == 1));
    engine.publish(
        |_| {},
        vec![MpvEvent::CommandReply {
            request_id: err_req,
            error: -12,
        }],
    );

    assert!(wait_for(|| {
        drain_screenshot_events(&session, &mut events);
        events.iter().any(|e| {
            matches!(e, ScreenshotEvent::Failed { request_id, message } if *request_id == err_req && message.contains("Screenshot failed"))
        })
    }));
    assert!(fs::read_dir(&valid_dir).unwrap().next().is_none());
}

#[test]
fn settings_rejects_relative_directory_and_resets_to_default() {
    let root = unique_temp_dir("okp-session-screenshot-settings");
    let (session, _engine) = session_with_profile(root.path());

    let rejected = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: None,
            directory: Some("relative/path".to_owned()),
            reset_directory: false,
        },
    });
    assert!(matches!(
        rejected,
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Unavailable { .. }
        }
    ));

    let custom = root.path().join("custom");
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: Some(ScreenshotFormat::Webp),
            directory: Some(custom.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    let QueryResult::ScreenshotSettings { settings } = session.query(&Query::ScreenshotSettings {})
    else {
        panic!("expected screenshot settings query reply");
    };
    assert_eq!(settings.format, ScreenshotFormat::Webp);
    assert!(settings.can_reset_directory);

    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: None,
            directory: None,
            reset_directory: true,
        },
    });
    let QueryResult::ScreenshotSettings { settings } = session.query(&Query::ScreenshotSettings {})
    else {
        panic!("expected screenshot settings query reply");
    };
    assert_eq!(settings.format, ScreenshotFormat::Webp);
    assert_eq!(settings.configured_directory, None);
    assert!(!settings.can_reset_directory);
    assert_eq!(settings.effective_directory, settings.default_directory);
}

#[test]
fn seek_or_source_change_during_capture_cancels_stale_screenshot_without_publishing() {
    for change in ["seek", "source"] {
        let root = unique_temp_dir("okp-session-screenshot-stale");
        let captures = root.path().join("captures");
        let (session, engine) = session_with_profile(root.path());
        load_video(&session, &engine, "/media/first.mkv", 4.0);
        let _ = session.dispatch(&Command::Screenshot {
            action: ScreenshotAction::SetSettings {
                format: Some(ScreenshotFormat::Png),
                directory: Some(captures.to_string_lossy().into_owned()),
                reset_directory: false,
            },
        });

        // Start a capture, then seek or open another video before libmpv replies.
        let capture = match session.dispatch(&Command::Screenshot {
            action: ScreenshotAction::SaveClean {},
        }) {
            DispatchResult::Screenshot {
                result: ScreenshotActionResult::Started { request_id },
            } => request_id,
            other => panic!("expected started capture: {other:?}"),
        };
        assert!(wait_for(|| lock(&engine.screenshots).len() == 1));

        let position = if change == "seek" {
            let _ = session.dispatch(&Command::Seek {
                seconds: 12.0,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            });
            12.0
        } else {
            // The other video is at the same time, so only its source tells it apart.
            load_video(&session, &engine, "/media/second.mkv", 4.0);
            4.0
        };
        engine.publish(
            |obs| {
                obs.playback.time_pos = Some(position);
            },
            vec![MpvEvent::ScreenshotRawReply {
                request_id: capture,
                frame: sample_raw_frame(0x11, 0x22, 0x33),
            }],
        );

        let mut events = Vec::new();
        assert!(
            wait_for(|| {
                drain_screenshot_events(&session, &mut events);
                events.iter().any(|e| {
                    matches!(e, ScreenshotEvent::Canceled { request_id, .. } if *request_id == capture)
                })
            }),
            "{change}: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ScreenshotEvent::Saved { .. })),
            "{change}: stale capture must never publish"
        );
        assert!(fs::read_dir(&captures).unwrap().next().is_none());
    }
}

#[test]
fn a_direct_play_film_is_asked_for_no_poster_frame() {
    let root = unique_temp_dir("okp-session-direct-play-poster");
    let (session, engine) = session_with_profile(root.path());
    let film = "okpjellyfin://00000000-0000-4000-8000-000000000802";
    let _ = session.dispatch(&Command::Open {
        source: MediaSource::url(film),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    let dimensions = VideoDimensions {
        width: 640,
        height: 360,
    };
    engine.publish(
        |obs| {
            obs.playback.duration = Some(4000.0);
            obs.playback.time_pos = Some(0.0);
            obs.video = Some(dimensions);
        },
        vec![
            MpvEvent::FileLoaded {
                video_dimensions: Some(dimensions),
            },
            MpvEvent::PlaybackRestart { path: None },
        ],
    );
    assert!(wait_for(
        || session.snapshot().status == Status::Playing && session.snapshot().video.is_some()
    ));
    // The cache check and the first capture each take a pass of the session.
    for second in 1..8 {
        publish_and_settle(&engine, |obs| {
            obs.playback.time_pos = Some(f64::from(second) * 10.0);
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(lock(&engine.screenshots).is_empty());
    let posters = root
        .path()
        .join("cache")
        .join(okp_core::url_poster::URL_POSTER_DIR);
    assert!(!posters.exists());
}
