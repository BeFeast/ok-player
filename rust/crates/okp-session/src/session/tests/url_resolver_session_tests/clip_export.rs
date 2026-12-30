//! #1240: a clip can be cut from an online video, not only from a local file.
use super::*;
use crate::clip_export::{
    ClipExportAction, ClipExportActionResult, ClipExportJobState, ClipExportJobView,
    ClipExportSource, ClipExportView, SessionClipExport,
};
use crate::clip_stream::ClipStream;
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

/// Open an address the player reads itself.
fn play_address(url: &str, duration: f64) -> (Session, Arc<FakeState>) {
    let (session, engine) = fake_session();
    assert!(matches!(
        session.dispatch(&open_url_cmd(url)),
        DispatchResult::Accepted { .. }
    ));
    engine.publish(
        |obs| {
            obs.playback.duration = Some(duration);
            obs.playback.time_pos = Some(4.0);
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    (session, engine)
}

/// FFmpeg encodes here, and a busy computer takes its time for that.
const EXPORT_LIMIT: Duration = Duration::from_secs(240);

/// Export `from..to` and return the finished job.
fn export(session: &Session, from: f64, to: f64, destination: &Path) -> ClipExportJobView {
    let started = start(session, from, to, destination);
    assert!(
        matches!(started, ClipExportActionResult::Started { .. }),
        "{started:?}"
    );
    let began = Instant::now();
    loop {
        let job = view(session).job;
        if !job.state.is_active() {
            return job;
        }
        assert!(
            began.elapsed() < EXPORT_LIMIT,
            "{} is not there after {EXPORT_LIMIT:?}: {job:?}",
            destination.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// What happens to a file from some offset on.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// The connection breaks, and those bytes are gone.
    Cut,
    /// The same, and the server never said how long the file is.
    CutUnannounced,
    /// YouTube sends the parts of a playlist chunked, without a length. The
    /// connection breaks between two chunks; nothing breaks past the end.
    CutChunked,
    /// The server falls silent and keeps the connection.
    Hang,
}

/// Serves `dir` like a media host, and records every requested range. A file that is
/// not there is a 404. A playlist under `moved/` redirects to its real place.
fn serve(
    dir: &Path,
    fault: Option<(&'static str, usize, Fault)>,
) -> (String, Arc<Mutex<Vec<String>>>) {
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
                if let Some(real) = name.strip_prefix("moved/")
                    && real.ends_with(".m3u8")
                {
                    return write!(
                        connection,
                        "HTTP/1.1 302 Found\r\nLocation: /{real}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .ok();
                }
                let Ok(body) = fs::read(dir.join(name)) else {
                    return connection
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .ok();
                };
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
                let (lost, fault) = fault
                    .filter(|(file, ..)| *file == name)
                    .map_or((usize::MAX, Fault::Cut), |(_, at, fault)| (at, fault));
                let silence = || thread::sleep(Duration::from_secs(600));
                if first >= lost {
                    if fault == Fault::Hang {
                        silence();
                    }
                    return connection
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .ok();
                }
                let status = if range.is_empty() {
                    "200 OK"
                } else {
                    "206 Partial Content"
                };
                let length = match fault {
                    Fault::CutUnannounced => String::new(),
                    Fault::CutChunked => "Transfer-Encoding: chunked\r\n".to_owned(),
                    Fault::Cut | Fault::Hang => format!("Content-Length: {}\r\n", part.len()),
                };
                write!(
                    connection,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}/mp4\r\nContent-Range: bytes {first}-{last}/{}\r\n{length}Connection: close\r\n\r\n",
                    body.len()
                )
                .ok()?;
                if fault == Fault::CutChunked {
                    for chunk in part[..part.len().min(lost - first)].chunks(16 * 1024) {
                        write!(connection, "{:x}\r\n", chunk.len()).ok()?;
                        connection.write_all(chunk).ok()?;
                        connection.write_all(b"\r\n").ok()?;
                    }
                    return (last < lost).then(|| connection.write_all(b"0\r\n\r\n").ok())?;
                }
                connection
                    .write_all(&part[..part.len().min(lost - first)])
                    .ok()?;
                if fault == Fault::Hang && last >= lost {
                    silence();
                }
                Some(())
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
fn picture_at(ffmpeg: &Path, file: &Path, seconds: &str) -> Vec<u8> {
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
    let (base, ranges) = serve(tmp.path(), None);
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
    let job = export(&session, 6.5, 9.5, &clip);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
    assert!((job.actual_duration_seconds.unwrap() - 3.0).abs() < 0.2);

    let first = picture_at(&ffmpeg, &clip, "0");
    let chosen = difference(&first, &picture_at(&ffmpeg, &video, "6.5"));
    for other in ["4", "6", "7"] {
        let other_frame = difference(&first, &picture_at(&ffmpeg, &video, other));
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
        let (session, _engine) = play_address(url, 30.0);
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

const LOST: &str = "Could not download this part of the video. Reopen the video and try again.";

fn assert_refused_as_lost(job: &ClipExportJobView, clip: &Path, case: &str) {
    assert_eq!(job.state, ClipExportJobState::Failed, "{case}: {job:?}");
    assert_eq!(job.detail_message.as_deref(), Some(LOST), "{case}");
    assert!(!clip.exists(), "{case}: a clip with a hole was published");
}

/// `testsrc2` differs in every frame, so the first picture tells where the clip starts.
fn assert_starts_at(ffmpeg: &Path, clip: &Path, second: &str) {
    let original = clip.with_file_name("original.mkv");
    encode(
        ffmpeg,
        "testsrc2=s=320x176:r=24:d=12",
        &[original.to_str().unwrap()],
    );
    let first = picture_at(ffmpeg, clip, "0");
    let chosen = difference(&first, &picture_at(ffmpeg, &original, second));
    for other in ["2", "4", "6"] {
        let other_frame = difference(&first, &picture_at(ffmpeg, &original, other));
        assert!(
            chosen * 2.0 < other_frame,
            "the clip starts nearer {other} s: {chosen} vs {other_frame}"
        );
    }
}

/// A page the resolver answers with YouTube's playlist of one quality.
fn playlist_page(base: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "title": "Parts", "duration": 12, "is_live": false, "url": format!("{base}/{name}.m3u8"),
    })
}

fn encode(ffmpeg: &Path, video: &str, output: &[&str]) {
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        video,
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=12",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "48",
        "-keyint_min",
        "48",
        "-sc_threshold",
        "0",
        "-c:a",
        "aac",
    ];
    args.extend(output);
    run(ffmpeg, &args);
}

/// FFmpeg skips a playlist segment it cannot read and still exits with 0.
#[test]
fn a_clip_with_a_lost_segment_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    for (kind, ext) in [("mpegts", "ts"), ("fmp4", "m4s")] {
        let tmp = TestDir::new();
        let name = "hls_playlist";
        let segments = tmp.path().join(format!("{name}-%d.{ext}"));
        encode(
            &ffmpeg,
            "testsrc2=s=320x176:r=24:d=12",
            &[
                "-f",
                "hls",
                "-hls_time",
                "2",
                "-hls_list_size",
                "0",
                "-hls_playlist_type",
                "vod",
                "-hls_segment_type",
                kind,
                "-hls_segment_filename",
                segments.to_str().unwrap(),
                tmp.path().join(format!("{name}.m3u8")).to_str().unwrap(),
            ],
        );
        let (base, _) = serve(tmp.path(), None);
        let (session, _engine) = play_page(&tmp, &playlist_page(&base, name));
        let whole = tmp.path().join(format!("whole-{kind}.mp4"));
        let job = export(&session, 3.0, 10.0, &whole);
        assert_eq!(job.state, ClipExportJobState::Completed, "{kind}: {job:?}");
        assert_starts_at(&ffmpeg, &whole, "3");

        // Seconds 6 to 8.
        fs::remove_file(tmp.path().join(format!("{name}-3.{ext}"))).unwrap();
        let holed = tmp.path().join(format!("holed-{kind}.mp4"));
        let job = export(&session, 3.0, 10.0, &holed);
        assert_refused_as_lost(&job, &holed, kind);
    }
}

/// Twelve seconds in parts of two, `part-0.ts` to `part-5.ts`.
fn transport_playlist(ffmpeg: &Path, dir: &Path) {
    encode(
        ffmpeg,
        "testsrc2=s=320x176:r=24:d=12",
        &[
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_filename",
            dir.join("part-%d.ts").to_str().unwrap(),
            dir.join("hls_playlist.m3u8").to_str().unwrap(),
        ],
    );
}

/// Only the start of one part arrives, whether or not the server said how long it is.
#[test]
fn a_clip_with_a_broken_segment_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    transport_playlist(&ffmpeg, tmp.path());
    let length = fs::metadata(tmp.path().join("part-3.ts")).unwrap().len();
    let length = usize::try_from(length).unwrap();
    let whole = Some(("part-3.ts", length, Fault::CutChunked));
    let (base, _) = serve(tmp.path(), whole);
    let (session, _engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
    let job = export(&session, 3.0, 10.0, &tmp.path().join("whole.mp4"));
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");

    // A twentieth, in whole transport packets: FFmpeg finds nothing wrong with it.
    let start = length / 20 / 188 * 188;
    for (case, fault) in [
        ("announced", Fault::Cut),
        ("unannounced", Fault::CutUnannounced),
        ("chunked", Fault::CutChunked),
    ] {
        let (base, _) = serve(tmp.path(), Some(("part-3.ts", start, fault)));
        let (session, _engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
        let clip = tmp.path().join("clip.mp4");
        let job = export(&session, 3.0, 10.0, &clip);
        assert_refused_as_lost(&job, &clip, case);
    }
}

/// The names in a playlist belong to the address it was finally read from.
#[test]
fn a_playlist_that_moved_can_be_cut() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    transport_playlist(&ffmpeg, tmp.path());
    let (base, _) = serve(tmp.path(), None);
    let (session, _engine) = play_page(&tmp, &playlist_page(&base, "moved/hls_playlist"));
    let clip = tmp.path().join("clip.mp4");
    let job = export(&session, 3.0, 10.0, &clip);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
}

/// The user, or quitting the player, must not wait for the server.
#[test]
fn cancelling_does_not_wait_for_a_silent_server() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    transport_playlist(&ffmpeg, tmp.path());
    let (base, requests) = serve(tmp.path(), Some(("part-3.ts", 1000, Fault::Hang)));
    let (session, _engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
    let before = requests.lock().unwrap().len();
    let clip = tmp.path().join("clip.mp4");
    let started = start(&session, 3.0, 10.0, &clip);
    assert!(
        matches!(started, ClipExportActionResult::Started { .. }),
        "{started:?}"
    );
    // The playlist and parts 0 to 3.
    assert!(wait_for(|| requests.lock().unwrap().len() >= before + 5));
    let asked = Instant::now();
    session.dispatch(&Command::ClipExport {
        action: ClipExportAction::Cancel {},
    });
    assert!(wait_for(|| !view(&session).job.state.is_active()));
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(view(&session).job.state, ClipExportJobState::Cancelled);
    assert!(!clip.exists());
}

/// FFmpeg must not give up before the reader does: it would call the part it has
/// the whole file.
#[test]
fn a_clip_whose_server_falls_silent_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let (video, audio) = split_noise(&ffmpeg, tmp.path());
    let length = usize::try_from(fs::metadata(&video).unwrap().len()).unwrap();
    // The last seconds of the clip.
    let (base, _) = serve(
        tmp.path(),
        Some(("video.mp4", length / 120 * 106, Fault::Hang)),
    );
    let stream = okp_core::url_resolver::parse_yt_dlp_json(
        &split_page(&base, &video, &audio).to_string(),
        PAGE,
    )
    .unwrap();
    let source = ClipExportSource {
        url: Some(PAGE.into()),
        stream: Some(
            ClipStream::resolved(&stream)
                .unwrap()
                .with_patience(Duration::from_secs(2)),
        ),
        loaded: true,
        duration: Some(120.0),
        ..ClipExportSource::default()
    };
    let clip = tmp.path().join("clip.mp4");
    let mut export = SessionClipExport::new(Arc::new(|| {}));
    let started = export.start(
        &source,
        100.0,
        107.0,
        ClipExportFormat::VideoClip,
        clip.to_str().unwrap(),
    );
    assert!(
        matches!(started, ClipExportActionResult::Started { .. }),
        "{started:?}"
    );
    assert!(wait_for(|| {
        export.poll();
        !export.job().state.is_active()
    }));
    assert_refused_as_lost(export.job(), &clip, "silence");
}

/// Each part of a playlist may be packed on its own, with counters from zero.
/// FFmpeg calls the joins corrupt, although every byte arrived.
#[test]
fn a_whole_playlist_of_independent_segments_can_be_cut() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    encode(
        &ffmpeg,
        "testsrc2=s=320x176:r=24:d=12",
        &[
            "-f",
            "segment",
            "-segment_format",
            "mpegts",
            "-segment_time",
            "2",
            "-segment_list",
            tmp.path().join("hls_playlist.m3u8").to_str().unwrap(),
            tmp.path().join("part-%d.ts").to_str().unwrap(),
        ],
    );
    let (base, _) = serve(tmp.path(), None);
    let (session, _engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
    let clip = tmp.path().join("clip.mp4");
    let job = export(&session, 3.0, 10.0, &clip);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
    assert_starts_at(&ffmpeg, &clip, "3");
}

/// A playlist of several qualities: FFmpeg would not take the one on screen.
#[test]
fn any_other_playlist_is_refused_before_a_download() {
    let tmp = TestDir::new();
    fs::write(tmp.path().join("master.m3u8"), "#EXTM3U\n").unwrap();
    let (base, ranges) = serve(tmp.path(), None);
    let direct = play_address(&format!("{base}/master.m3u8"), 12.0);
    let page = play_page(&tmp, &playlist_page(&base, "master"));
    for (kind, (session, _engine)) in [("direct", direct), ("page", page)] {
        // The resolver may look at the address of a page before it plays.
        let before = ranges.lock().unwrap().len();
        let refused = view(&session);
        assert!(!refused.source_eligible, "{kind}");
        assert_eq!(
            refused.source_reason.as_deref(),
            Some(crate::clip_stream::PLAYLIST),
            "{kind}"
        );
        let started = start(&session, 3.0, 6.0, &tmp.path().join("clip.mp4"));
        assert!(
            matches!(started, ClipExportActionResult::Rejected { .. }),
            "{kind}"
        );
        assert_eq!(ranges.lock().unwrap().len(), before, "{kind}");
    }
}

/// Two minutes of video with sound, and its sound alone.
fn split_noise(ffmpeg: &Path, dir: &Path) -> (PathBuf, PathBuf) {
    // Noise, so the files are far larger than one read.
    let noise = "anoisesrc=r=48000:d=120";
    let (video, audio) = (dir.join("video.mp4"), dir.join("audio.m4a"));
    run(
        ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x176:r=24:d=120",
            "-f",
            "lavfi",
            "-i",
            noise,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "48",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "320k",
            "-movflags",
            "+faststart",
            video.to_str().unwrap(),
        ],
    );
    run(
        ffmpeg,
        &[
            "-i",
            video.to_str().unwrap(),
            "-map",
            "0:a",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            audio.to_str().unwrap(),
        ],
    );
    (video, audio)
}

fn split_page(base: &str, video: &Path, audio: &Path) -> serde_json::Value {
    let address = |file: &Path| format!("{base}/{}", file.file_name().unwrap().to_str().unwrap());
    serde_json::json!({
        "title": "Cut", "duration": 120, "is_live": false,
        "requested_formats": [
            { "url": address(video), "vcodec": "avc1", "acodec": "none" },
            { "url": address(audio), "vcodec": "none", "acodec": "mp4a" },
        ],
    })
}

#[test]
fn a_clip_whose_download_breaks_off_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let (video, audio) = split_noise(&ffmpeg, tmp.path());
    let length = |file: &Path| usize::try_from(fs::metadata(file).unwrap().len()).unwrap();
    let clip = tmp.path().join("clip.mp4");

    // About second 104 of 120, inside the clip.
    let (base, _) = serve(
        tmp.path(),
        Some(("audio.m4a", length(&audio) / 120 * 104, Fault::Cut)),
    );
    let (session, engine) = play_page(&tmp, &split_page(&base, &video, &audio));
    engine.publish(|obs| obs.playback.duration = Some(120.0), vec![]);
    assert!(wait_for(|| view(&session).source_duration == Some(120.0)));
    let job = export(&session, 100.0, 107.0, &clip);
    assert_refused_as_lost(&job, &clip, "separate sound");

    let (base, _) = serve(
        tmp.path(),
        Some(("video.mp4", length(&video) / 120 * 104, Fault::Cut)),
    );
    let (session, _engine) = play_address(&format!("{base}/video.mp4"), 120.0);
    let job = export(&session, 100.0, 107.0, &clip);
    assert_refused_as_lost(&job, &clip, "one file");
    // What did arrive can still be cut.
    let job = export(&session, 20.0, 23.0, &clip);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
}

/// A long still picture, a pause in the sound or cover art is not a lost part.
#[test]
fn whole_files_of_every_shape_can_be_cut() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let path = |name: &str| tmp.path().join(name).to_str().unwrap().to_owned();
    let picture = "testsrc2=s=320x176:r=24:d=12";
    encode(
        &ffmpeg,
        picture,
        &[
            "-vf",
            "select='not(between(t,5,8))'",
            "-fps_mode",
            "vfr",
            &path("still.mkv"),
        ],
    );
    encode(
        &ffmpeg,
        picture,
        &["-af", "aselect='not(between(t,5,8))'", &path("pause.mkv")],
    );
    encode(&ffmpeg, picture, &["-f", "mpegts", &path("transport.ts")]);
    run(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=64x64",
            "-frames:v",
            "1",
            &path("cover.jpg"),
        ],
    );
    run(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=12",
            "-i",
            &path("cover.jpg"),
            "-map",
            "0:a",
            "-map",
            "1:v",
            "-c:a",
            "aac",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
            &path("cover.m4a"),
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
            &path("sound.m4a"),
        ],
    );
    let (base, _) = serve(tmp.path(), None);
    for name in [
        "still.mkv",
        "pause.mkv",
        "transport.ts",
        "cover.m4a",
        "sound.m4a",
    ] {
        let (session, _engine) = play_address(&format!("{base}/{name}"), 12.0);
        let clip = tmp.path().join(format!("{name}.mp4"));
        let job = export(&session, 3.0, 10.0, &clip);
        assert_eq!(job.state, ClipExportJobState::Completed, "{name}: {job:?}");
        if name == "pause.mkv" || name == "transport.ts" {
            assert_starts_at(&ffmpeg, &clip, "3");
        }
    }
}

/// FFmpeg on its own prefers the track with more channels.
#[test]
fn a_clip_keeps_the_first_language() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let film = tmp.path().join("film.mkv");
    run(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x176:r=24:d=12",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=500:sample_rate=48000:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1500:sample_rate=48000:duration=12",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac:a:0",
            "2",
            "-ac:a:1",
            "6",
            "-disposition:a:0",
            "0",
            film.to_str().unwrap(),
        ],
    );
    let (base, _) = serve(tmp.path(), None);
    let (session, _engine) = play_address(&format!("{base}/film.mkv"), 12.0);
    let clip = tmp.path().join("clip.mp4");
    let job = export(&session, 3.0, 6.0, &clip);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
    // One second, away from the cut.
    let sound = run(
        &ffmpeg,
        &[
            "-i",
            clip.to_str().unwrap(),
            "-map",
            "0:a:0",
            "-ss",
            "1",
            "-t",
            "1",
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "s16le",
            "-",
        ],
    );
    let samples: Vec<_> = sound
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    let cycles = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    assert!((480..=520).contains(&cycles), "{cycles} Hz");
}

/// The first part of a playlist and the clip can be hours apart. A GIF must not fill
/// the time between them with frames: here that would take over 7 GB.
#[test]
fn a_gif_from_deep_inside_a_playlist_stays_small() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    transport_playlist(&ffmpeg, tmp.path());
    let picture = "testsrc2=s=320x176:r=24:d=24";
    encode(
        &ffmpeg,
        picture,
        &[
            "-an",
            "-output_ts_offset",
            "7200",
            "-f",
            "segment",
            "-segment_format",
            "mpegts",
            "-segment_time",
            "2",
            tmp.path().join("far-%d.ts").to_str().unwrap(),
        ],
    );
    let mut playlist = "#EXTM3U\n#EXTINF:2,\npart-0.ts\n#EXTINF:7198,\nnot-needed.ts\n".to_owned();
    for part in 0..12 {
        playlist.push_str(&format!("#EXTINF:2,\nfar-{part}.ts\n"));
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    fs::write(tmp.path().join("hls_playlist.m3u8"), playlist).unwrap();
    // macOS has no such limit; there the test only checks the result.
    let limited = tmp.path().join("limited-ffmpeg");
    okp_test_fixtures::write_executable(
        &limited,
        format!(
            "#!/bin/sh\nulimit -v 3000000 2>/dev/null\nMALLOC_ARENA_MAX=2 exec '{}' \"$@\"\n",
            ffmpeg.display()
        ),
    );

    let (base, _) = serve(tmp.path(), None);
    let (session, engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
    engine.publish(|obs| obs.playback.duration = Some(7224.0), vec![]);
    assert!(wait_for(|| view(&session).source_duration == Some(7224.0)));
    session.dispatch(&Command::ClipExport {
        action: ClipExportAction::Configure {
            mode: okp_core::clip_export::ClipExporterMode::Executable,
            executable: Some(limited.to_string_lossy().into_owned()),
        },
    });
    let gif = tmp.path().join("clip.gif");
    let job = export_gif(&session, 7212.0, 7214.0, &gif);
    assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");

    let original = tmp.path().join("original.mkv");
    encode(&ffmpeg, picture, &["-an", original.to_str().unwrap()]);
    let first = picture_at(&ffmpeg, &gif, "0");
    let chosen = difference(&first, &picture_at(&ffmpeg, &original, "12"));
    let other = difference(&first, &picture_at(&ffmpeg, &original, "14"));
    assert!(chosen * 2.0 < other, "{chosen} vs {other}");
}

fn export_gif(session: &Session, from: f64, to: f64, gif: &Path) -> ClipExportJobView {
    session.dispatch(&Command::ClipExport {
        action: ClipExportAction::Start {
            start_seconds: from,
            end_seconds: to,
            format: ClipExportFormat::AnimatedGif,
            destination: gif.to_string_lossy().into_owned(),
        },
    });
    assert!(wait_for(|| !view(session).job.state.is_active()));
    view(session).job
}

fn frame_count(ffmpeg: &Path, file: &Path) -> usize {
    let listing = run(
        ffmpeg,
        &[
            "-i",
            file.to_str().unwrap(),
            "-map",
            "0:v",
            "-c",
            "copy",
            "-f",
            "framecrc",
            "-",
        ],
    );
    String::from_utf8(listing)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#'))
        .count()
}

/// An online file gives the same GIF as the same file on disk, also when its own
/// clock does not start at zero.
#[test]
fn a_gif_of_an_online_file_matches_the_local_one() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let picture = "testsrc2=s=320x176:r=24:d=12";
    let film = tmp.path().join("film.mp4");
    let shifted = tmp.path().join("shifted.ts");
    encode(
        &ffmpeg,
        picture,
        &["-movflags", "+faststart", film.to_str().unwrap()],
    );
    encode(
        &ffmpeg,
        picture,
        &[
            "-output_ts_offset",
            "100",
            "-f",
            "mpegts",
            shifted.to_str().unwrap(),
        ],
    );

    let (session, engine) = fake_session();
    session.dispatch(&Command::Open {
        source: MediaSource::local(&film),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    engine.publish(
        |obs| {
            obs.playback.duration = Some(12.0);
            obs.playback.time_pos = Some(4.0);
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    let local = tmp.path().join("local.gif");
    let expected = export_gif(&session, 5.0, 8.0, &local);
    assert_eq!(
        expected.state,
        ClipExportJobState::Completed,
        "{expected:?}"
    );

    let (base, _) = serve(tmp.path(), None);
    for name in ["film.mp4", "shifted.ts"] {
        let (session, _engine) = play_address(&format!("{base}/{name}"), 12.0);
        let online = tmp.path().join(format!("{name}.gif"));
        let job = export_gif(&session, 5.0, 8.0, &online);
        assert_eq!(job.state, ClipExportJobState::Completed, "{name}: {job:?}");
        assert_eq!(
            frame_count(&ffmpeg, &online),
            frame_count(&ffmpeg, &local),
            "{name}"
        );
        assert_eq!(
            job.actual_duration_seconds, expected.actual_duration_seconds,
            "{name}"
        );
        let same = difference(
            &picture_at(&ffmpeg, &online, "0"),
            &picture_at(&ffmpeg, &local, "0"),
        );
        let next = difference(
            &picture_at(&ffmpeg, &online, "0"),
            &picture_at(&ffmpeg, &local, "0.5"),
        );
        assert!(same * 2.0 < next, "{name}: {same} vs {next}");
    }
}
