//! #1240: a clip can be cut from an online video, not only from a local file.
use super::*;
use crate::clip_export::{
    ClipExportAction, ClipExportActionResult, ClipExportJobState, ClipExportView,
};
use okp_core::clip_export::{ClipExportFormat, ClipExporterConfig, discover_ffmpeg};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command as Process;

const PAGE: &str = "https://www.youtube.com/watch?v=fixture1240";

fn view(session: &Session) -> ClipExportView {
    match session.query(&Query::ClipExport {
        start_text: None,
        end_text: None,
        format: None,
    }) {
        QueryResult::ClipExport { view } => view,
        other => panic!("expected ClipExport, got {other:?}"),
    }
}

fn start(session: &Session, from: f64, to: f64, destination: &Path) -> ClipExportActionResult {
    match session.dispatch(&Command::ClipExport {
        action: ClipExportAction::Start {
            start_seconds: from,
            end_seconds: to,
            format: ClipExportFormat::VideoClip,
            destination: destination.to_string_lossy().into_owned(),
        },
    }) {
        DispatchResult::ClipExport { result } => result,
        other => panic!("expected ClipExport, got {other:?}"),
    }
}

fn play_page(tmp: &TestDir, reply: &serde_json::Value) -> (Session, Arc<FakeState>) {
    fs::write(tmp.path().join("reply.json"), reply.to_string()).unwrap();
    let script = format!("cat '{}'", tmp.path().join("reply.json").display());
    let fake = write_fake_yt_dlp(tmp.path(), &script);
    let (session, engine) = fake_session();
    engine.report_loads.store(true, Ordering::SeqCst);
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(fake),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&open_url_cmd(PAGE)),
        DispatchResult::Accepted { .. }
    ));
    wait_for_resolved_open(&session, &engine, tmp.path());
    engine.publish_for_loads(
        |obs| {
            obs.playback.duration = Some(12.0);
            obs.playback.time_pos = Some(1.0);
        },
        vec![(
            MpvEvent::FileLoaded {
                video_dimensions: None,
            },
            Some(1),
        )],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    (session, engine)
}

/// Serves `dir` like YouTube's media host, and records every requested range.
fn serve(dir: &Path) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let ranges: Arc<Mutex<Vec<String>>> = Arc::default();
    let (dir, log) = (dir.to_owned(), Arc::clone(&ranges));
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(mut connection) = connection else {
                return;
            };
            let (dir, log) = (dir.clone(), Arc::clone(&log));
            thread::spawn(move || {
                let mut lines = BufReader::new(connection.try_clone().unwrap()).lines();
                let request = lines.next()?.ok()?;
                let name = request.split(' ').nth(1)?.trim_start_matches('/');
                let mut range = String::new();
                for line in lines {
                    let line = line.ok()?;
                    if line.is_empty() {
                        break;
                    }
                    if let Some((header, value)) = line.split_once(':')
                        && header.eq_ignore_ascii_case("range")
                    {
                        value.trim().clone_into(&mut range);
                    }
                }
                let body = fs::read(dir.join(name)).ok()?;
                log.lock().unwrap().push(range.clone());
                let (first, last) = range
                    .strip_prefix("bytes=")
                    .and_then(|range| range.split_once('-'))
                    .unwrap_or(("0", ""));
                let first: usize = first.parse().ok()?;
                let last = last
                    .parse()
                    .unwrap_or(usize::MAX)
                    .min(body.len().saturating_sub(1));
                let kind = if name.starts_with("audio") {
                    "audio"
                } else {
                    "video"
                };
                let part = body.get(first..=last)?;
                write!(
                    connection,
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {kind}/mp4\r\nContent-Range: bytes {first}-{last}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    part.len()
                )
                .ok()?;
                connection.write_all(part).ok()
            });
        }
    });
    (base, ranges)
}

fn run(ffmpeg: &Path, args: &[&str]) -> Vec<u8> {
    let output = Process::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// One small grey picture of `file` at `seconds`.
fn picture(ffmpeg: &Path, file: &Path, seconds: &str) -> Vec<u8> {
    let frame = run(
        ffmpeg,
        &[
            "-i",
            file.to_str().unwrap(),
            "-ss",
            seconds,
            "-frames:v",
            "1",
            "-vf",
            "scale=80:44,format=gray",
            "-f",
            "rawvideo",
            "-",
        ],
    );
    assert_eq!(frame.len(), 80 * 44);
    frame
}

fn difference(a: &[u8], b: &[u8]) -> f64 {
    let sum: u32 = a
        .iter()
        .zip(b)
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum();
    f64::from(sum) / a.len() as f64
}

/// YouTube sends video and audio separately and throttles open-ended requests.
#[test]
fn a_clip_of_a_page_with_separate_audio_starts_at_the_chosen_frame() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let video = tmp.path().join("video.mp4");
    let audio = tmp.path().join("audio.m4a");
    // A keyframe every 4 s, so the cut below is far from one.
    run(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x176:r=24:d=12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "96",
            "-movflags",
            "+frag_keyframe+empty_moov+default_base_moof",
            video.to_str().unwrap(),
        ],
    );
    run(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=12",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
            audio.to_str().unwrap(),
        ],
    );
    let (base, ranges) = serve(tmp.path());
    let (session, _engine) = play_page(
        &tmp,
        &serde_json::json!({
            "title": "Me vs. You", "duration": 12, "is_live": false,
            "requested_formats": [
                { "url": format!("{base}/video.mp4"), "vcodec": "avc1", "acodec": "none" },
                { "url": format!("{base}/audio.m4a"), "vcodec": "none", "acodec": "mp4a" },
            ],
        }),
    );
    let ready = view(&session);
    assert!(ready.source_eligible, "{:?}", ready.source_reason);
    assert_eq!(ready.source_title.as_deref(), Some("Me vs. You"));

    let clip = tmp.path().join("clip.mp4");
    let started = start(&session, 6.5, 9.5, &clip);
    assert!(
        matches!(started, ClipExportActionResult::Started { .. }),
        "{started:?}"
    );
    assert!(wait_for(|| !view(&session).job.state.is_active()));
    let job = view(&session).job;
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
    assert!((job.actual_duration_seconds.unwrap() - 3.0).abs() < 0.2);

    let first = picture(&ffmpeg, &clip, "0");
    let chosen = difference(&first, &picture(&ffmpeg, &video, "6.5"));
    for other in ["4", "6", "7"] {
        let other_frame = difference(&first, &picture(&ffmpeg, &video, other));
        assert!(
            chosen * 2.0 < other_frame,
            "the clip starts nearer {other} s: {chosen} vs {other_frame}"
        );
    }
    let sound = run(
        &ffmpeg,
        &[
            "-i",
            clip.to_str().unwrap(),
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "s16le",
            "-",
        ],
    );
    assert!(sound.len() > 2 * 8000 * 2, "the clip lost its sound");
    let ranges = ranges.lock().unwrap();
    assert!(!ranges.is_empty());
    assert!(
        ranges
            .iter()
            .all(|range| !range.is_empty() && !range.ends_with('-')),
        "an open-ended request is throttled: {ranges:?}"
    );
}

#[test]
fn a_live_page_says_why_it_cannot_be_cut() {
    let tmp = TestDir::new();
    let (session, _engine) = play_page(
        &tmp,
        &serde_json::json!({
            "title": "On air", "is_live": true, "url": "http://127.0.0.1:9001/live.mp4",
        }),
    );
    let refused = view(&session);
    assert!(!refused.source_eligible);
    assert_eq!(
        refused.source_reason.as_deref(),
        Some("A live stream cannot be exported as a clip.")
    );
    assert!(matches!(
        start(&session, 2.0, 5.0, &tmp.path().join("live.mp4")),
        ClipExportActionResult::Rejected { .. }
    ));
}

/// The player opens such an address itself, with or without a file extension.
#[test]
fn an_address_the_player_opened_itself_can_be_cut() {
    for url in [
        "https://example.test/stream.mp4",
        "https://example.test/stream",
    ] {
        let (session, engine) = fake_session();
        assert!(matches!(
            session.dispatch(&open_url_cmd(url)),
            DispatchResult::Accepted { .. }
        ));
        engine.publish(
            |obs| {
                obs.playback.duration = Some(30.0);
                obs.playback.time_pos = Some(4.0);
            },
            vec![MpvEvent::FileLoaded {
                video_dimensions: None,
            }],
        );
        session.dispatch(&Command::ClipExport {
            action: ClipExportAction::Configure {
                mode: okp_core::clip_export::ClipExporterMode::Executable,
                executable: Some("/bin/sh".into()),
            },
        });
        assert!(
            wait_for(|| view(&session).source_eligible),
            "{url}: {:?}",
            view(&session).source_reason
        );
    }
}
