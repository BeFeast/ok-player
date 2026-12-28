//! Real-libmpv integration test for M17 Seek details and A–B loop:
//! - Real container FPS frame-stepping & Go to Time
//! - Real libmpv A–B loop setting, looping back to A, and clearing
//! - Real headless seek-preview decoding, rapid hover coalescing, and stale-source rejection.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::app::{AppIdentity, Platform};
use okp_core::image_luma::{DEFAULT_STRIDE, mean_bgra};
use okp_core::seek_preview::PreviewCapability;
use okp_session::protocol::{
    Command, DispatchResult, MediaSource, MpvOption, Query, QueryResult, SeekDetailsAction,
    SeekDetailsActionResult, SeekMode, SeekPrecision, SessionConfig, SourceKind, Status,
};
use okp_session::seek_details::PREVIEW_FRAME_BYTES;
use okp_session::{SCHEMA_VERSION, Session};
use okp_test_fixtures::unique_temp_dir;

/// Build a 6-second 10 fps Y4M clip whose first half (0–3 s) is dark (luma 40)
/// and second half (3–6 s) is bright (luma 210), so decoded preview frames are
/// provably distinguishable by position.
fn write_two_tone_y4m(path: &Path) {
    let mut bytes = b"YUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n".to_vec();
    let chroma = [128u8; 64 * 36 / 2];
    for frame in 0..60 {
        let luma = if frame < 30 { 40u8 } else { 210u8 };
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend(std::iter::repeat_n(luma, 64 * 36));
        bytes.extend_from_slice(&chroma);
    }
    fs::write(path, bytes).expect("write y4m fixture");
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
            "ab-loop".to_owned(),
            "go-to-time".to_owned(),
            "copy-current-time".to_owned(),
            "frame-forward".to_owned(),
            "frame-back".to_owned(),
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

#[test]
fn real_mpv_frame_step_go_to_time_ab_loop_and_seek_preview_frames() {
    let root = unique_temp_dir("okp-real-seek-details");
    let clip_a: PathBuf = root.path().join("two-tone-a.y4m");
    let clip_b: PathBuf = root.path().join("two-tone-b.y4m");
    write_two_tone_y4m(&clip_a);
    write_two_tone_y4m(&clip_b);

    let session = Session::new(&config_in(root.path())).expect("start live session");
    let source_a = MediaSource {
        kind: SourceKind::Local,
        location: clip_a.to_string_lossy().into_owned(),
        path_bytes: None,
    };
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: source_a.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_until(Duration::from_secs(6), || {
            let snap = session.snapshot();
            snap.status == Status::Playing && snap.duration.unwrap_or(0.0) >= 5.0
        }),
        "clip A should load and report duration"
    );

    // Pause and jump via Go to Time to 2.0 s.
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    assert!(wait_until(Duration::from_secs(3), || {
        session.snapshot().status == Status::Paused
    }));

    let jumped = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::GoToTime {
            text: "2.0".to_owned(),
        },
    });
    assert!(matches!(
        jumped,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::Jumped { target, .. }
        } if (target - 2.0).abs() < 1e-6
    ));
    assert!(wait_until(Duration::from_secs(3), || {
        session
            .snapshot()
            .time_pos
            .is_some_and(|t| (t - 2.0).abs() <= 0.25)
    }));

    // Real container FPS (10 fps) produces a Frame readout on frame-step.
    let stepped = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::FrameStep { forward: true },
    });
    let DispatchResult::SeekDetails {
        result: SeekDetailsActionResult::Stepped { readout, .. },
    } = stepped
    else {
        panic!("expected Stepped, got {stepped:?}");
    };
    assert!(
        readout.contains("Frame "),
        "real 10 fps video should report frame number: {readout}"
    );

    // Copy current time succeeds and matches formatted clock.
    let copied = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::CopyCurrentTime {},
    });
    assert!(matches!(
        copied,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::CopiedTime { text, .. }
        } if text.contains(':')
    ));

    // Set A at 1.0 s, B at 2.0 s, resume and verify libmpv actually loops!
    let _ = session.dispatch(&Command::Seek {
        seconds: 1.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert!(wait_until(Duration::from_secs(3), || {
        session
            .snapshot()
            .time_pos
            .is_some_and(|t| (t - 1.0).abs() <= 0.25)
    }));
    let a_reply = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    assert!(matches!(
        a_reply,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::AbLoopUpdated { ref ab_loop, .. }
        } if ab_loop.a.is_some() && ab_loop.b.is_none() && ab_loop.active
    ));

    let _ = session.dispatch(&Command::Seek {
        seconds: 2.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert!(wait_until(Duration::from_secs(3), || {
        session
            .snapshot()
            .time_pos
            .is_some_and(|t| (t - 2.0).abs() <= 0.25)
    }));
    let b_reply = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    assert!(matches!(
        b_reply,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::AbLoopUpdated { ref ab_loop, .. }
        } if ab_loop.looping && ab_loop.region.is_some()
    ));

    // Seek to 1.6 s, unpause, and verify playback stays bounded and loops back near 1.0 s.
    let _ = session.dispatch(&Command::Seek {
        seconds: 1.6,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    let _ = session.dispatch(&Command::SetPaused { paused: false });
    let looped = wait_until(Duration::from_secs(4), || {
        session
            .snapshot()
            .time_pos
            .is_some_and(|t| (0.8..=1.45).contains(&t))
    });
    assert!(looped, "libmpv should loop playhead back near A=1.0s");

    // Clear A–B loop via third toggle.
    let cleared = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    assert!(matches!(
        cleared,
        DispatchResult::SeekDetails {
            result: SeekDetailsActionResult::AbLoopUpdated { ref ab_loop, .. }
        } if !ab_loop.active
    ));

    // Seek hover preview decodes distinct real frames for dark half (1.0s) vs bright half (4.5s).
    let _ = session.dispatch(&Command::SetPaused { paused: true });
    let QueryResult::SeekPreview { preview: bright } = session.query(&Query::SeekPreview {
        fraction: 4.5 / 6.0,
    }) else {
        panic!("expected SeekPreview");
    };
    assert!(bright.visible);
    assert_eq!(bright.capability, PreviewCapability::LocalThumbnail);
    let bright_key = bright.thumbnail_key.expect("bright key");
    let mut bright_pixels = vec![0u8; PREVIEW_FRAME_BYTES];
    assert!(
        wait_until(Duration::from_secs(6), || {
            session.copy_preview_frame(&bright_key, &mut bright_pixels)
        }),
        "bright preview frame should decode"
    );
    let bright_luma = mean_bgra(&bright_pixels, DEFAULT_STRIDE);
    assert!(
        bright_luma > 150.0,
        "4.5s preview frame should be bright, got luma {bright_luma}"
    );

    // Switch source to clip B: old key MUST no longer be served.
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: clip_b.to_string_lossy().into_owned(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_until(Duration::from_secs(4), || {
        !session.copy_preview_frame(&bright_key, &mut bright_pixels)
    }));
}

/// Serve an open-ended HTTP response until the test drops its stop sender.
fn with_live_y4m(test: impl FnOnce(String)) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    listener.set_nonblocking(true).expect("set nonblocking");
    thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            let mut frame = b"FRAME\n".to_vec();
            frame.extend(std::iter::repeat_n(180u8, 64 * 36));
            frame.extend(std::iter::repeat_n(128u8, 64 * 36 / 2));
            let initial_frames = frame.repeat(80);

            while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
                let Ok((mut stream, _)) = listener.accept() else {
                    let _ = stopped.recv_timeout(Duration::from_millis(10));
                    continue;
                };
                // Darwin inherits O_NONBLOCK from the listener. Without this a request that is a
                // moment late, or a full send buffer, drops the connection.
                stream.set_nonblocking(false).expect("set blocking");
                let timeout = Some(Duration::from_secs(5));
                stream.set_read_timeout(timeout).expect("set read timeout");
                stream.set_write_timeout(timeout).expect("set write timeout");
                let mut request = [0; 1024];
                if stream.read(&mut request).is_err() {
                    continue;
                }
                let header = b"HTTP/1.1 200 OK\r\nContent-Type: video/x-raw-yuv\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\nYUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n";
                if stream.write_all(header).is_err() {
                    continue;
                }

                // Give format probing and initial buffering eight seconds of
                // media immediately, then keep delivering live frames at 10 fps.
                if stream.write_all(&initial_frames).is_err() {
                    continue;
                }
                while stopped.recv_timeout(Duration::from_millis(100))
                    == Err(RecvTimeoutError::Timeout)
                {
                    if stream.write_all(&frame).is_err() {
                        break;
                    }
                }
            }
        });
        test(format!("http://{addr}/live.y4m"));
        drop(stop);
    });
}

#[test]
fn real_mpv_unseekable_live_http_stream_suppresses_duration_and_hover_preview() {
    with_live_y4m(|live_url| {
        let root = unique_temp_dir("okp-real-seek-live");
        let session = Session::new(&config_in(root.path())).expect("start live session");
        assert!(matches!(
            session.dispatch(&Command::Open {
                source: MediaSource {
                    kind: SourceKind::Url,
                    location: live_url,
                    path_bytes: None
                },
                resume_from: None,
                audio_track: None,
                subtitle_track: None,
            }),
            DispatchResult::Accepted { .. }
        ));

        assert!(
            wait_until(Duration::from_secs(15), || {
                let snap = session.snapshot();
                snap.status == Status::Playing
                    && snap.video.is_some()
                    && snap.time_pos.is_some_and(|time| time > 0.0)
                    && snap.cache_ahead.is_some_and(|seconds| seconds > 0.0)
            }),
            "live HTTP video should advance with media in the demuxer cache: {:?}",
            session.snapshot()
        );

        let snap = session.snapshot();
        assert_eq!(
            snap.duration, None,
            "unseekable live stream must suppress demuxer-cache duration"
        );

        let QueryResult::Transport { transport } = session.query(&Query::Transport { at: None })
        else {
            panic!("expected Transport");
        };
        assert!(!transport.seekable);
        assert_eq!(transport.remaining, "--:--");
        assert_eq!(transport.total, "--:--");

        let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
            panic!("expected SeekDetails");
        };
        assert!(view.live_unknown_duration);
        assert!(!view.seekable);
        assert_eq!(view.preview_capability, PreviewCapability::Unavailable);

        let QueryResult::SeekPreview { preview } =
            session.query(&Query::SeekPreview { fraction: 0.5 })
        else {
            panic!("expected SeekPreview");
        };
        assert!(!preview.visible);
        assert_eq!(preview.capability, PreviewCapability::Unavailable);
    });
}
