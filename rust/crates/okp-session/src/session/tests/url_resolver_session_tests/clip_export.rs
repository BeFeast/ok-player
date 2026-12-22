//! #1240: a clip can be cut from an online video, not only from a local file.
use super::*;
use crate::clip_export::{
    ClipExportAction, ClipExportActionResult, ClipExportJobState, ClipExportJobView, ClipExportView,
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

/// Export `from..to` and return the finished job.
fn export(session: &Session, from: f64, to: f64, destination: &Path) -> ClipExportJobView {
    let started = start(session, from, to, destination);
    assert!(
        matches!(started, ClipExportActionResult::Started { .. }),
        "{started:?}"
    );
    assert!(wait_for(|| !view(session).job.state.is_active()));
    view(session).job
}

/// Serves `dir` like a media host, and records every requested range. A file that is
/// not there is a 404. `cut` names a file whose bytes from that offset on are lost.
fn serve(dir: &Path, cut: Option<(&'static str, usize)>) -> (String, Arc<Mutex<Vec<String>>>) {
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
                let lost = cut.map_or(
                    usize::MAX,
                    |(file, at)| {
                        if file == name { at } else { usize::MAX }
                    },
                );
                if first >= lost {
                    return connection
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .ok();
                }
                let status = if range.is_empty() {
                    "200 OK"
                } else {
                    "206 Partial Content"
                };
                write!(
                    connection,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}/mp4\r\nContent-Range: bytes {first}-{last}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    part.len()
                )
                .ok()?;
                connection
                    .write_all(&part[..part.len().min(lost - first)])
                    .ok()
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
    let first = picture(ffmpeg, clip, "0");
    let chosen = difference(&first, &picture(ffmpeg, &original, second));
    for other in ["2", "4", "6"] {
        let other_frame = difference(&first, &picture(ffmpeg, &original, other));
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
        let whole = tmp.path().join("whole.mp4");
        let job = export(&session, 3.0, 10.0, &whole);
        assert_eq!(job.state, ClipExportJobState::Completed, "{kind}: {job:?}");
        assert_starts_at(&ffmpeg, &whole, "3");

        // Seconds 6 to 8.
        fs::remove_file(tmp.path().join(format!("{name}-3.{ext}"))).unwrap();
        let holed = tmp.path().join("holed.mp4");
        let job = export(&session, 3.0, 10.0, &holed);
        assert_refused_as_lost(&job, &holed, kind);
    }
}

/// Half of one part arrives.
#[test]
fn a_clip_with_a_broken_segment_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    let segments = tmp.path().join("part-%d.ts");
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
            "-hls_segment_filename",
            segments.to_str().unwrap(),
            tmp.path().join("hls_playlist.m3u8").to_str().unwrap(),
        ],
    );
    let half = fs::metadata(tmp.path().join("part-3.ts")).unwrap().len() / 2;
    let (base, _) = serve(
        tmp.path(),
        Some(("part-3.ts", usize::try_from(half).unwrap())),
    );
    let (session, _engine) = play_page(&tmp, &playlist_page(&base, "hls_playlist"));
    let clip = tmp.path().join("clip.mp4");
    let job = export(&session, 3.0, 10.0, &clip);
    assert_refused_as_lost(&job, &clip, "half a part");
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

#[test]
fn a_clip_whose_download_breaks_off_is_not_published() {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let tmp = TestDir::new();
    // Noise, so the files are far larger than one read.
    let noise = "anoisesrc=r=48000:d=120";
    let (video, audio) = (tmp.path().join("video.mp4"), tmp.path().join("audio.m4a"));
    run(
        &ffmpeg,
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
        &ffmpeg,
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
    let page = |base: &str| {
        serde_json::json!({
            "title": "Cut", "duration": 120, "is_live": false,
            "requested_formats": [
                { "url": format!("{base}/video.mp4"), "vcodec": "avc1", "acodec": "none" },
                { "url": format!("{base}/audio.m4a"), "vcodec": "none", "acodec": "mp4a" },
            ],
        })
    };
    let length = |file: &Path| usize::try_from(fs::metadata(file).unwrap().len()).unwrap();
    let clip = tmp.path().join("clip.mp4");

    // About second 104 of 120, inside the clip.
    let (base, _) = serve(tmp.path(), Some(("audio.m4a", length(&audio) / 120 * 104)));
    let (session, engine) = play_page(&tmp, &page(&base));
    engine.publish(|obs| obs.playback.duration = Some(120.0), vec![]);
    assert!(wait_for(|| view(&session).source_duration == Some(120.0)));
    let job = export(&session, 100.0, 107.0, &clip);
    assert_refused_as_lost(&job, &clip, "separate sound");

    let (base, _) = serve(tmp.path(), Some(("video.mp4", length(&video) / 120 * 104)));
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
