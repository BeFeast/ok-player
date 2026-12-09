//! Real-libmpv integration test for M19 Clean and subtitled screenshots and copy:
//! - Real source-sized clean PNG vs subtitled PNG (pixel-verified distinct bytes & dimensions)
//! - Configured JPEG format output
//! - Clipboard clean frame staging + immediate deletion on ConsumeClipboard
//! - Unwritable destination explicit failure without false success

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::app::{AppIdentity, Platform};
use okp_core::screenshot::ScreenshotMode;
use okp_core::settings::ScreenshotFormat;
use okp_session::protocol::{
    Command, DispatchResult, Event, MediaSource, MpvOption, Query, QueryResult, ScreenshotAction,
    ScreenshotActionResult, ScreenshotEvent, SessionConfig, SourceKind, Status,
};
use okp_session::{SCHEMA_VERSION, Session};
use okp_test_fixtures::unique_temp_dir;

/// Build a 6-second 10 fps 320x180 dark-gray Y4M clip alongside a bright SRT subtitle.
fn write_subtitled_y4m_fixture(root: &Path) -> PathBuf {
    let video = root.join("capture-fixture.y4m");
    let subtitle = root.join("capture-fixture.srt");
    let mut bytes = b"YUV4MPEG2 W320 H180 F10:1 Ip A1:1 C420jpeg\n".to_vec();
    let luma = vec![40u8; 320 * 180];
    let chroma = vec![128u8; 320 * 180 / 2];
    for _ in 0..60 {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend_from_slice(&luma);
        bytes.extend_from_slice(&chroma);
    }
    fs::write(&video, bytes).expect("write y4m");
    fs::write(
        &subtitle,
        "1\n00:00:00,000 --> 00:00:05,500\nSUBTITLE VERIFICATION LINE ONE\nSUBTITLE VERIFICATION LINE TWO\n\n",
    )
    .expect("write srt");
    video
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

fn config_in(root: &Path) -> SessionConfig {
    SessionConfig {
        schema_version: SCHEMA_VERSION,
        app: AppIdentity {
            name: "OK Player".to_owned(),
            platform: Platform::MacOs,
        },
        data_dir: root.join("data"),
        config_dir: root.join("config"),
        cache_dir: root.join("cache"),
        hwdec: Some("no".to_owned()),
        mpv_options: vec![
            MpvOption {
                name: "ao".to_owned(),
                value: "null".to_owned(),
            },
            MpvOption {
                name: "vo".to_owned(),
                value: "null".to_owned(),
            },
        ],
        shell_commands: vec![
            "save-frame".to_owned(),
            "save-frame-with-subtitles".to_owned(),
            "copy-frame".to_owned(),
        ],
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn wait_for_screenshot_event(
    session: &Session,
    request_id: u64,
    timeout: Duration,
) -> Option<ScreenshotEvent> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for event in session.drain_events() {
            if let Event::Screenshot { event } = event {
                match &event {
                    ScreenshotEvent::Saved { request_id: id, .. }
                    | ScreenshotEvent::ClipboardReady { request_id: id, .. }
                    | ScreenshotEvent::Canceled { request_id: id, .. }
                    | ScreenshotEvent::Failed { request_id: id, .. }
                        if *id == request_id =>
                    {
                        return Some(event);
                    }
                    _ => {}
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    None
}

#[test]
fn real_mpv_clean_subtitled_jpeg_clipboard_and_unwritable_failure() {
    let root = unique_temp_dir("okp-real-screenshots");
    let video = write_subtitled_y4m_fixture(root.path());
    let output_dir = root.path().join("captures");

    let session = Session::new(&config_in(root.path())).expect("start live session");

    // Configure destination folder + PNG format.
    let set_reply = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: Some(ScreenshotFormat::Png),
            directory: Some(output_dir.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    assert!(matches!(
        set_reply,
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Done { .. }
        }
    ));

    // Open subtitled fixture playing until multiple frames have been drawn to the VO
    // and the auto-loaded subtitle sidecar is selected, then pause for deterministic captures.
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: video.to_string_lossy().into_owned(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_until(Duration::from_secs(6), || {
            let snap = session.snapshot();
            snap.status == Status::Playing
                && snap.video.is_some()
                && snap.time_pos.unwrap_or(0.0) >= 0.4
                && snap.tracks.iter().any(|track| {
                    track.kind == okp_session::protocol::TrackKind::Subtitle && track.selected
                })
        }),
        "fixture should advance past 0.4 s with video dimensions and selected sidecar subtitle"
    );
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    assert!(
        wait_until(Duration::from_secs(3), || {
            session.snapshot().status == Status::Paused
        }),
        "fixture should pause cleanly before capturing screenshots"
    );

    // 1. Save clean PNG.
    let clean_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("clean save start failed: {other:?}"),
    };
    let clean_path = match wait_for_screenshot_event(&session, clean_req, Duration::from_secs(8)) {
        Some(ScreenshotEvent::Saved {
            path,
            mode: ScreenshotMode::Clean,
            format: ScreenshotFormat::Png,
            ..
        }) => PathBuf::from(path),
        other => panic!("expected Saved clean PNG, got {other:?}"),
    };
    let clean_bytes = fs::read(&clean_path).expect("read clean png");
    assert_eq!(
        png_dimensions(&clean_bytes),
        Some((320, 180)),
        "clean screenshot must match source video dimensions"
    );

    // 2. Save subtitled PNG.
    let sub_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveWithSubtitles {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("subtitled save start failed: {other:?}"),
    };
    let sub_path = match wait_for_screenshot_event(&session, sub_req, Duration::from_secs(8)) {
        Some(ScreenshotEvent::Saved {
            path,
            mode: ScreenshotMode::WithSubtitles,
            format: ScreenshotFormat::Png,
            ..
        }) => PathBuf::from(path),
        other => panic!("expected Saved subtitled PNG, got {other:?}"),
    };
    let sub_bytes = fs::read(&sub_path).expect("read subtitled png");
    assert_eq!(
        png_dimensions(&sub_bytes),
        Some((320, 180)),
        "subtitled screenshot must match source video dimensions"
    );
    assert_ne!(
        clean_bytes, sub_bytes,
        "subtitled capture must differ from clean capture when an active cue is present"
    );

    // 3. Copy clean frame to clipboard staging and consume it.
    let copy_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::CopyFrame {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("copy frame start failed: {other:?}"),
    };
    let staged_clip = match wait_for_screenshot_event(&session, copy_req, Duration::from_secs(8)) {
        Some(ScreenshotEvent::ClipboardReady { path, .. }) => PathBuf::from(path),
        other => panic!("expected ClipboardReady, got {other:?}"),
    };
    let clip_bytes = fs::read(&staged_clip).expect("read staged clipboard png");
    assert_eq!(png_dimensions(&clip_bytes), Some((320, 180)));
    assert_eq!(
        clip_bytes, clean_bytes,
        "copy frame must capture the clean video plane without subtitles"
    );
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::ConsumeClipboard {
            request_id: copy_req,
        },
    });
    assert!(
        !staged_clip.exists(),
        "clipboard staging file must be deleted after ConsumeClipboard"
    );

    // 4. Switch configured format to JPEG and capture.
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: Some(ScreenshotFormat::Jpeg),
            directory: None,
            reset_directory: false,
        },
    });
    let QueryResult::ScreenshotSettings { settings } = session.query(&Query::ScreenshotSettings {})
    else {
        panic!("expected ScreenshotSettings query result");
    };
    assert_eq!(settings.format, ScreenshotFormat::Jpeg);

    let jpg_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("jpeg save start failed: {other:?}"),
    };
    let jpg_path = match wait_for_screenshot_event(&session, jpg_req, Duration::from_secs(8)) {
        Some(ScreenshotEvent::Saved {
            path,
            format: ScreenshotFormat::Jpeg,
            ..
        }) => PathBuf::from(path),
        other => panic!("expected Saved JPEG, got {other:?}"),
    };
    let jpg_bytes = fs::read(&jpg_path).expect("read jpeg");
    assert_eq!(jpg_path.extension().and_then(|e| e.to_str()), Some("jpg"));
    assert!(
        jpg_bytes.len() > 2 && jpg_bytes[0] == 0xFF && jpg_bytes[1] == 0xD8,
        "JPEG output must carry valid SOI marker"
    );

    // 5. Unwritable target fails explicitly without false success.
    let blocked = root.path().join("blocked-target");
    fs::write(&blocked, b"not-a-directory").unwrap();
    let _ = session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SetSettings {
            format: None,
            directory: Some(blocked.to_string_lossy().into_owned()),
            reset_directory: false,
        },
    });
    let fail_req = match session.dispatch(&Command::Screenshot {
        action: ScreenshotAction::SaveClean {},
    }) {
        DispatchResult::Screenshot {
            result: ScreenshotActionResult::Started { request_id },
        } => request_id,
        other => panic!("expected started capture against blocked dir: {other:?}"),
    };
    match wait_for_screenshot_event(&session, fail_req, Duration::from_secs(5)) {
        Some(ScreenshotEvent::Failed { message, .. }) => {
            assert!(
                message.contains("Couldn't save screenshot to"),
                "failure message must identify failing target: {message}"
            );
        }
        other => panic!("expected explicit Failed event for blocked destination, got {other:?}"),
    }
}
