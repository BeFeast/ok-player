use super::*;
use crate::clip_export::{
    ClipExportAudio, ClipExportSource, NetworkClipFacts, ReplayCopyState, SessionClipExport,
};
use crate::protocol::{
    ClipExportAction, ClipExportActionResult, ClipExportFormat, ClipExportJobState, ClipExportView,
    ClipExporterMode, SeekDetailsAction,
};
use okp_core::ab_loop::AbLoopPoints;
use okp_core::clip_export::NetworkClipBlock;
use std::fs;
use std::path::{Path, PathBuf};

fn query_clip_export(
    session: &Session,
    start_text: Option<&str>,
    end_text: Option<&str>,
    format: Option<ClipExportFormat>,
) -> ClipExportView {
    match session.query(&Query::ClipExport {
        start_text: start_text.map(str::to_owned),
        end_text: end_text.map(str::to_owned),
        format,
    }) {
        QueryResult::ClipExport { view } => view,
        other => panic!("expected ClipExport query result, got {other:?}"),
    }
}

fn dispatch_clip_export(session: &Session, action: ClipExportAction) -> ClipExportActionResult {
    match session.dispatch(&Command::ClipExport { action }) {
        DispatchResult::ClipExport { result } => result,
        other => panic!("expected ClipExport dispatch result, got {other:?}"),
    }
}

fn wait_for_export<F>(session: &Session, predicate: F) -> ClipExportView
where
    F: Fn(&ClipExportView) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let view = query_clip_export(session, None, None, None);
        if predicate(&view) {
            return view;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for clip export state; last view: {view:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, body).expect("write fake ffmpeg script");
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

fn partials_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(".partial"))
        })
        .collect()
}

fn open_loaded_local(session: &Session, fake: &Arc<FakeState>, path: &Path, duration: f64) {
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: path.to_string_lossy().into_owned(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    fake.publish(
        |obs| {
            obs.playback.duration = Some(duration);
            obs.playback.time_pos = Some(2.0);
            obs.playback.paused = true;
            obs.title = Some("Demo Clip.mkv".to_owned());
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    let _ = session.snapshot();
}

fn open_loaded_url(session: &Session, fake: &Arc<FakeState>, url: &str, duration: Option<f64>) {
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: url.to_owned(),
                path_bytes: None
            },
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        }),
        DispatchResult::Accepted { .. }
    ));
    fake.publish(
        |obs| {
            obs.playback.duration = duration;
            obs.playback.time_pos = Some(4.0);
            obs.playback.paused = true;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    let _ = session.snapshot();
}

/// A fake FFmpeg that records every invocation, one argument per line, and
/// either writes a 3-second clip or fails the way FFmpeg reports an HTTP error.
#[cfg(unix)]
fn recording_ffmpeg(dir: &Path, name: &str, fail_with: Option<&str>) -> (PathBuf, PathBuf) {
    let log = dir.join(format!("{name}.args"));
    let failure = fail_with.map_or_else(String::new, |line| format!("echo '{line}' >&2\nexit 1\n"));
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" >> '{log}'
printf '%s\n' '--' >> '{log}'
if [ "$5" = "-i" ] && [ "$7" = "-f" ] && [ "$8" = "null" ]; then
  echo "out_time_us=3000000"
  echo "progress=end"
  exit 0
fi
{failure}for arg in "$@"; do
  last="$arg"
done
printf 'NETWORK_CLIP' > "$last"
echo "out_time_us=3000000"
echo "progress=end"
exit 0
"#,
        log = log.display(),
    );
    (write_executable_script(dir, name, &script), log)
}

/// Each recorded invocation's arguments.
fn recorded_runs(log: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .split("--\n")
        .filter(|run| !run.is_empty())
        .map(|run| run.lines().map(str::to_owned).collect())
        .collect()
}

fn input_of(run: &[String]) -> &str {
    let at = run.iter().position(|arg| arg == "-i").expect("an input");
    &run[at + 1]
}

#[cfg(unix)]
#[test]
fn direct_http_stream_exports_the_selected_range_without_opening_a_local_file() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let url = "https://media.example.test/films/demo.mp4?sig=SECRET123";
    let (ffmpeg, log) = recording_ffmpeg(root.path(), "ffmpeg", None);
    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Executable,
                executable: Some(ffmpeg.to_string_lossy().into_owned()),
            },
        ),
        ClipExportActionResult::Configured {}
    );
    open_loaded_url(&session, &fake, url, Some(30.0));

    let view = query_clip_export(&session, Some("00:02"), Some("00:05"), None);
    assert!(view.source_eligible, "{:?}", view.source_reason);
    assert!(view.range_ready, "{}", view.range_reason);
    assert_eq!(view.source_reason, None);
    assert_eq!(view.source_duration, Some(30.0));

    let dest = root.path().join("stream clip.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::StartForSource {
                source_generation: view.source_generation.unwrap(),
                start_seconds: 2.0,
                end_seconds: 5.0,
                format: ClipExportFormat::VideoClip,
                destination: dest.to_string_lossy().into_owned(),
                audio: ClipExportAudio::Original,
            },
        ),
        ClipExportActionResult::Started { .. }
    ));
    let done = wait_for_export(&session, |v| !v.job.state.is_active());
    assert_eq!(
        done.job.state,
        ClipExportJobState::Completed,
        "{:?}",
        done.job
    );
    assert_eq!(fs::read(&dest).unwrap(), b"NETWORK_CLIP");
    assert!(partials_in(root.path()).is_empty());

    let runs = recorded_runs(&log);
    let encode = &runs[0];
    assert_eq!(input_of(encode), url);
    let whitelist = encode
        .iter()
        .position(|arg| arg == "-protocol_whitelist")
        .expect("the stream input is restricted");
    assert_eq!(encode[whitelist + 1], "http,https,tcp,tls,crypto");
    let seek = encode.iter().position(|arg| arg == "-ss").unwrap();
    assert_eq!(encode[seek + 1], "2.000");
    // The duration check reads the local result, never the network again.
    assert_eq!(runs.len(), 2);
    assert_ne!(input_of(&runs[1]), url);
}

#[cfg(unix)]
#[test]
fn a_failed_stream_read_explains_itself_without_the_signed_address() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let url = "https://media.example.test/films/demo.mp4?sig=SECRET123";
    let (ffmpeg, _) = recording_ffmpeg(
        root.path(),
        "ffmpeg",
        Some(&format!(
            "{url}: Server returned 403 Forbidden (access denied)"
        )),
    );
    let _ = dispatch_clip_export(
        &session,
        ClipExportAction::Configure {
            mode: ClipExporterMode::Executable,
            executable: Some(ffmpeg.to_string_lossy().into_owned()),
        },
    );
    open_loaded_url(&session, &fake, url, Some(30.0));
    let dest = root.path().join("denied.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 2.0,
                end_seconds: 5.0,
                format: ClipExportFormat::VideoClip,
                destination: dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));
    let failed = wait_for_export(&session, |v| v.job.state == ClipExportJobState::Failed);
    let detail = failed.job.detail_message.unwrap();
    assert_eq!(
        detail,
        "the stream: Server returned 403 Forbidden (access denied)"
    );
    assert!(!dest.exists());
    assert!(partials_in(root.path()).is_empty());
}

#[test]
fn live_unsupported_and_private_network_sources_each_say_why() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let reason = |session: &Session| {
        let view = query_clip_export(session, Some("00:02"), Some("00:05"), None);
        assert!(!view.source_eligible && !view.range_ready);
        view.source_reason.unwrap()
    };

    // A direct stream that plays without a length is live or unseekable.
    open_loaded_url(&session, &fake, "https://media.example.test/live.ts", None);
    assert_eq!(reason(&session), NetworkClipBlock::Live.reason());

    open_loaded_url(
        &session,
        &fake,
        "rtsp://camera.example.test/stream",
        Some(30.0),
    );
    assert_eq!(
        reason(&session),
        NetworkClipBlock::UnsupportedProtocol.reason()
    );

    assert!(matches!(
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        }),
        DispatchResult::History { .. }
    ));
    open_loaded_url(
        &session,
        &fake,
        "https://video.example.test/watch?v=demo",
        Some(30.0),
    );
    assert_eq!(reason(&session), NetworkClipBlock::PrivateSession.reason());
}

#[cfg(unix)]
#[test]
fn an_online_video_with_a_replay_copy_is_cut_from_the_local_copy() {
    let root = tempfile::tempdir().unwrap();
    let copy = root.path().join("replay-copy.mp4");
    fs::write(&copy, b"replay bytes").unwrap();
    let (ffmpeg, log) = recording_ffmpeg(root.path(), "ffmpeg", None);
    let mut export = SessionClipExport::new(Arc::new(|| {}));
    let _ = export.configure(
        ClipExporterMode::Executable,
        Some(ffmpeg.to_string_lossy().into_owned()),
    );
    let page = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    let mut source = ClipExportSource {
        url: Some(page.to_owned()),
        loaded: true,
        duration: Some(212.0),
        position: Some(30.0),
        title: Some("Demo Video".to_owned()),
        network: Some(NetworkClipFacts {
            replay: ReplayCopyState::Saving,
            ..NetworkClipFacts::default()
        }),
        ..ClipExportSource::default()
    };
    let view = export.view(&source, AbLoopPoints::default(), None, None, None);
    assert!(!view.source_eligible);
    assert_eq!(
        view.source_reason.as_deref(),
        Some(NetworkClipBlock::AwaitingReplayCopy.reason())
    );

    source.network.as_mut().unwrap().replay_copy = Some(copy.clone());
    let view = export.view(&source, AbLoopPoints::default(), None, None, None);
    assert!(view.source_eligible, "{:?}", view.source_reason);
    assert!(view.range_ready);
    assert_eq!(view.suggested_filename, "Demo Video 00-30 to 00-40.mp4");

    // The copy itself is never a valid destination.
    assert!(matches!(
        export.start(
            &source,
            30.0,
            33.0,
            ClipExportFormat::VideoClip,
            &copy.to_string_lossy()
        ),
        ClipExportActionResult::Rejected { .. }
    ));
    let dest = root.path().join("from replay.mp4");
    assert!(matches!(
        export.start(
            &source,
            30.0,
            33.0,
            ClipExportFormat::VideoClip,
            &dest.to_string_lossy()
        ),
        ClipExportActionResult::Started { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(15);
    while export.job().state.is_active() {
        assert!(Instant::now() < deadline, "export did not finish");
        thread::sleep(Duration::from_millis(20));
        let _ = export.poll();
    }
    assert_eq!(export.job().state, ClipExportJobState::Completed);
    assert_eq!(fs::read(&dest).unwrap(), b"NETWORK_CLIP");
    assert_eq!(fs::read(&copy).unwrap(), b"replay bytes");
    let runs = recorded_runs(&log);
    assert_eq!(input_of(&runs[0]), copy.to_string_lossy());
    assert!(
        !runs[0]
            .iter()
            .any(|arg| arg == "-protocol_whitelist" || arg.contains("youtube"))
    );
}

#[test]
fn plain_exports_reject_media_replaced_while_the_save_picker_was_open() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first.mkv");
    let second = root.path().join("second.mkv");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();
    open_loaded_local(&session, &fake, &first, 18.0);
    let generation = query_clip_export(&session, None, None, None)
        .source_generation
        .unwrap();
    // The replacement has the same displayed title, duration and valid range.
    open_loaded_local(&session, &fake, &second, 18.0);
    let current = query_clip_export(&session, None, None, None);
    assert_ne!(current.source_generation, Some(generation));
    for format in [ClipExportFormat::VideoClip, ClipExportFormat::AnimatedGif] {
        let dest = root.path().join("first").with_extension(format.extension());
        let action = serde_json::from_value(serde_json::json!({
            "start_for_source": {
                "source_generation": generation, "start_seconds": 2.0, "end_seconds": 5.0,
                "format": format, "destination": dest, "audio": "muted"
            }
        }))
        .unwrap();
        assert_eq!(
            dispatch_clip_export(&session, action),
            ClipExportActionResult::Rejected {
                reason: "Media changed. Reopen Export Clip.".into()
            }
        );
        assert!(!dest.exists());
        assert!(partials_in(root.path()).is_empty());
        assert_eq!(
            query_clip_export(&session, None, None, None).job.state,
            ClipExportJobState::Idle
        );
    }
}

#[test]
fn ineligible_sources_and_missing_tooling_explain_why_and_refuse_start() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("demo.mkv");
    fs::write(&source, b"source media").unwrap();

    // 1. Idle (no media)
    let idle = query_clip_export(&session, None, None, None);
    assert!(!idle.source_eligible);
    assert!(!idle.range_ready);
    assert!(idle.source_reason.unwrap().contains("video or audio file"));

    // 2. A site page without a replay copy explains why export is unavailable.
    open_loaded_url(
        &session,
        &fake,
        "https://example.test/watch?v=demo",
        Some(30.0),
    );
    let net_view = query_clip_export(&session, Some("00:02"), Some("00:05"), None);
    assert!(!net_view.source_eligible);
    assert!(!net_view.range_ready);
    let reason = net_view.source_reason.unwrap();
    assert!(
        reason.starts_with("Clips from this site are cut from its replay copy"),
        "{reason}"
    );
    assert_eq!(net_view.range_reason, reason);

    let rejected = dispatch_clip_export(
        &session,
        ClipExportAction::Start {
            start_seconds: 2.0,
            end_seconds: 5.0,
            format: ClipExportFormat::VideoClip,
            destination: root.path().join("out.mp4").to_string_lossy().into_owned(),
        },
    );
    assert!(matches!(rejected, ClipExportActionResult::Rejected { .. }));

    // 3. Local file with disabled FFmpeg reports missing tooling.
    open_loaded_local(&session, &fake, &source, 18.0);
    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Disabled,
                executable: None,
            },
        ),
        ClipExportActionResult::Configured {}
    );
    let missing = query_clip_export(&session, Some("00:02"), Some("00:05"), None);
    assert!(!missing.source_eligible);
    assert!(!missing.ffmpeg_available);
    assert!(missing.source_reason.as_deref().unwrap().contains("FFmpeg"));
}

#[cfg(unix)]
#[test]
fn export_publishes_verified_output_and_rejects_duration_mismatch_without_clobbering() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("clip-source.mkv");
    fs::write(&source, b"original-source-bytes").unwrap();
    let unrelated_partial = root.path().join("other.partial.mp4");
    fs::write(&unrelated_partial, b"keep-me").unwrap();

    open_loaded_local(&session, &fake, &source, 18.0);
    // Set A=2.0, B=5.0 through the real M17 A-B loop state machine.
    fake.publish(|obs| obs.playback.time_pos = Some(2.0), vec![]);
    let _ = session.snapshot();
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    fake.publish(|obs| obs.playback.time_pos = Some(5.0), vec![]);
    let _ = session.snapshot();
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });

    // Fake ffmpeg that writes a valid output on encode and reports 3.04s on probe.
    let good_ffmpeg = write_executable_script(
        root.path(),
        "fake-ffmpeg-good",
        r#"#!/bin/sh
if [ "$5" = "-i" ] && [ "$7" = "-f" ] && [ "$8" = "null" ]; then
  echo "out_time_us=3040000"
  echo "progress=end"
  exit 0
fi
for arg in "$@"; do
  last="$arg"
done
echo "out_time_us=1500000"
echo "progress=continue"
printf 'FAKE_MP4_DATA_3S' > "$last"
echo "out_time_us=3040000"
echo "progress=end"
exit 0
"#,
    );

    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Executable,
                executable: Some(good_ffmpeg.to_string_lossy().into_owned()),
            },
        ),
        ClipExportActionResult::Configured {}
    );

    let ready = query_clip_export(&session, None, None, Some(ClipExportFormat::VideoClip));
    assert!(ready.source_eligible);
    assert!(ready.range_ready);
    assert_eq!(ready.default_start, Some(2.0));
    assert_eq!(ready.default_end, Some(5.0));
    assert_eq!(ready.suggested_filename, "Demo Clip 00-02 to 00-05.mp4");

    let dest = root.path().join("exported.mp4");
    let started = dispatch_clip_export(
        &session,
        ClipExportAction::StartForSource {
            source_generation: ready.source_generation.unwrap(),
            audio: ClipExportAudio::Original,
            start_seconds: 2.0,
            end_seconds: 5.0,
            format: ClipExportFormat::VideoClip,
            destination: dest.to_string_lossy().into_owned(),
        },
    );
    assert!(matches!(started, ClipExportActionResult::Started { .. }));

    let completed = wait_for_export(&session, |v| v.job.state == ClipExportJobState::Completed);
    assert_eq!(completed.job.actual_duration_seconds, Some(3.04));
    assert_eq!(completed.job.output_bytes, Some(16));
    assert!(
        completed
            .job
            .detail_message
            .as_deref()
            .unwrap()
            .contains("3.04 s")
    );
    assert_eq!(fs::read(&dest).unwrap(), b"FAKE_MP4_DATA_3S");
    assert_eq!(fs::read(&source).unwrap(), b"original-source-bytes");
    assert_eq!(partials_in(root.path()), vec![unrelated_partial.clone()]);

    // Now test duration mismatch: fake ffmpeg reports 9.50s for a 3.0s request.
    let mismatch_ffmpeg = write_executable_script(
        root.path(),
        "fake-ffmpeg-mismatch",
        r#"#!/bin/sh
if [ "$5" = "-i" ] && [ "$7" = "-f" ] && [ "$8" = "null" ]; then
  echo "out_time_us=9500000"
  echo "progress=end"
  exit 0
fi
for arg in "$@"; do
  last="$arg"
done
printf 'WRONG_DURATION_DATA' > "$last"
echo "out_time_us=3000000"
echo "progress=end"
exit 0
"#,
    );
    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Executable,
                executable: Some(mismatch_ffmpeg.to_string_lossy().into_owned()),
            },
        ),
        ClipExportActionResult::Configured {}
    );
    let bad_dest = root.path().join("mismatch.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 2.0,
                end_seconds: 5.0,
                format: ClipExportFormat::VideoClip,
                destination: bad_dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));
    let failed = wait_for_export(&session, |v| v.job.state == ClipExportJobState::Failed);
    assert!(
        failed
            .job
            .detail_message
            .as_deref()
            .unwrap()
            .contains("did not match requested range")
    );
    assert!(
        !bad_dest.exists(),
        "mismatched-duration output must never be published"
    );
    assert_eq!(partials_in(root.path()), vec![unrelated_partial]);
}

#[cfg(unix)]
#[test]
fn cancel_and_failure_clean_owned_partials_and_preserve_original_and_unrelated_files() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("clip-source.mkv");
    fs::write(&source, b"keep-original-intact").unwrap();
    let unrelated = root.path().join("unrelated.partial.mp4");
    fs::write(&unrelated, b"untouched").unwrap();

    open_loaded_local(&session, &fake, &source, 18.0);

    // 1. Slow script to verify real cancellation & partial cleanup.
    let slow_ffmpeg = write_executable_script(
        root.path(),
        "fake-ffmpeg-slow",
        r#"#!/bin/sh
trap 'exit 143' TERM INT
for arg in "$@"; do
  last="$arg"
done
printf 'PARTIAL_BYTES' > "$last"
echo "out_time_us=1000000"
echo "progress=continue"
sleep 15
"#,
    );
    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Executable,
                executable: Some(slow_ffmpeg.to_string_lossy().into_owned()),
            },
        ),
        ClipExportActionResult::Configured {}
    );
    let cancel_dest = root.path().join("cancelled.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 1.0,
                end_seconds: 6.0,
                format: ClipExportFormat::VideoClip,
                destination: cancel_dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));

    // Wait until progress arrives (confirming ffmpeg spawned and wrote partial).
    let _running = wait_for_export(&session, |v| {
        v.job.state == ClipExportJobState::Running && v.job.progress_percent.unwrap_or(0) > 0
    });
    assert!(matches!(
        dispatch_clip_export(&session, ClipExportAction::Cancel {}),
        ClipExportActionResult::Cancelling { .. }
    ));

    let cancelled = wait_for_export(&session, |v| v.job.state == ClipExportJobState::Cancelled);
    assert_eq!(cancelled.job.status_label, "Export canceled");
    assert!(!cancel_dest.exists());
    assert_eq!(fs::read(&source).unwrap(), b"keep-original-intact");
    assert_eq!(partials_in(root.path()), vec![unrelated.clone()]);

    // 2. Failing script reports stderr message and cleans owned partial.
    let fail_ffmpeg = write_executable_script(
        root.path(),
        "fake-ffmpeg-fail",
        r#"#!/bin/sh
for arg in "$@"; do
  last="$arg"
done
printf 'BROKEN_PARTIAL' > "$last"
echo "Simulated encoder failure: unsupported pixel format" >&2
exit 1
"#,
    );
    assert_eq!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Configure {
                mode: ClipExporterMode::Executable,
                executable: Some(fail_ffmpeg.to_string_lossy().into_owned()),
            },
        ),
        ClipExportActionResult::Configured {}
    );
    let fail_dest = root.path().join("failed.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 1.0,
                end_seconds: 4.0,
                format: ClipExportFormat::VideoClip,
                destination: fail_dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));

    let failed = wait_for_export(&session, |v| v.job.state == ClipExportJobState::Failed);
    assert!(
        failed
            .job
            .detail_message
            .as_deref()
            .unwrap()
            .contains("Simulated encoder failure")
    );
    assert!(!fail_dest.exists());
    assert_eq!(fs::read(&source).unwrap(), b"keep-original-intact");
    assert_eq!(partials_in(root.path()), vec![unrelated]);

    // Dismiss resets job state to Idle.
    assert_eq!(
        dispatch_clip_export(&session, ClipExportAction::Dismiss {}),
        ClipExportActionResult::Dismissed {}
    );
    let after_dismiss = query_clip_export(&session, None, None, None);
    assert_eq!(after_dismiss.job.state, ClipExportJobState::Idle);
}

/// Inspect every video and audio stream without requiring a separate ffprobe.
fn assert_clip_streams(ffmpeg: &Path, clip: &Path, expected_types: &[&str]) {
    let output = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(clip)
        .args([
            "-map",
            "0:v",
            "-map",
            "0:a?",
            "-c",
            "copy",
            "-f",
            "streamhash",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    let types: Vec<_> = report
        .lines()
        .map(|line| line.split(',').nth(1).unwrap())
        .collect();
    assert_eq!(
        types, expected_types,
        "unexpected streams in {clip:?}: {report}"
    );
}

#[test]
fn real_ffmpeg_exports_mp4_and_gif_with_verified_actual_duration() {
    let config = okp_core::clip_export::ClipExporterConfig::default();
    let Some(ffmpeg) = okp_core::clip_export::discover_ffmpeg(&config) else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("real-source.mkv");
    let tags = root.path().join("source.ffmeta");
    fs::write(
        &tags,
        ";FFMETADATA1\ntitle=private-source-label\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=7000\ntitle=private-chapter-label\n",
    ).unwrap();
    let gen_status = std::process::Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=24:d=8",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=8",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=8",
            "-f",
            "ffmetadata",
            "-i",
            tags.to_str().unwrap(),
            "-map_metadata",
            "3",
            "-map_chapters",
            "3",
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
            "-g",
            "24",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-ac",
            "1",
            "-threads",
            "1",
            source.to_str().unwrap(),
        ])
        .status()
        .expect("generate fixture with ffmpeg");
    assert!(gen_status.success(), "ffmpeg fixture generation failed");
    let source_bytes_before = fs::read(&source).unwrap();
    assert_clip_streams(&ffmpeg, &source, &["v", "a", "a"]);
    let metadata = |file: &Path| {
        let output = std::process::Command::new(&ffmpeg)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(file)
            .args(["-f", "ffmetadata", "-"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let original_tags = metadata(&source);
    assert!(original_tags.contains("private-source-label"));
    assert!(original_tags.contains("private-chapter-label"));

    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 8.0);

    // The same interval must keep only the first track by default, or no audio when muted.
    for (name, audio, streams) in [
        ("real-clip.mp4", ClipExportAudio::Original, &["v", "a"][..]),
        ("muted-clip.mp4", ClipExportAudio::Muted, &["v"][..]),
    ] {
        let dest = root.path().join(name);
        assert!(matches!(
            dispatch_clip_export(
                &session,
                ClipExportAction::StartWithAudio {
                    audio,
                    start_seconds: 2.0,
                    end_seconds: 5.0,
                    format: ClipExportFormat::VideoClip,
                    destination: dest.to_string_lossy().into_owned(),
                },
            ),
            ClipExportActionResult::Started { .. }
        ));
        let done = wait_for_export(&session, |v| !v.job.state.is_active());
        assert_eq!(
            done.job.state,
            ClipExportJobState::Completed,
            "{name}: {:?}",
            done.job
        );
        let actual = done.job.actual_duration_seconds.unwrap();
        assert!(
            (actual - 3.0).abs() <= 0.5,
            "{name}: expected 3 s, got {actual} s"
        );
        assert!(fs::metadata(&dest).unwrap().len() > 0);
        assert_clip_streams(&ffmpeg, &dest, streams);
        let tags = metadata(&dest);
        assert!(
            !tags.contains("private-") && !tags.contains("[CHAPTER]"),
            "{tags}"
        );
        assert!(partials_in(root.path()).is_empty());
    }

    // Check one second away from the cut so AAC padding cannot affect the tone.
    let pcm = std::process::Command::new(&ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(root.path().join("real-clip.mp4"))
        .args([
            "-map", "0:a:0", "-ss", "1", "-t", "1", "-ac", "1", "-ar", "8000", "-f", "s16le", "-",
        ])
        .output()
        .unwrap();
    assert!(
        pcm.status.success(),
        "{}",
        String::from_utf8_lossy(&pcm.stderr)
    );
    let samples: Vec<_> = pcm
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    let cycles = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    assert!(
        (430..=450).contains(&cycles),
        "expected the first (440 Hz) track, got {cycles} cycles"
    );

    // GIF remains silent.
    let gif_dest = root.path().join("real-clip.gif");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 1.0,
                end_seconds: 3.0,
                format: ClipExportFormat::AnimatedGif,
                destination: gif_dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));
    let gif_done = wait_for_export(&session, |v| {
        matches!(
            v.job.state,
            ClipExportJobState::Completed | ClipExportJobState::Failed
        )
    });
    assert_eq!(
        gif_done.job.state,
        ClipExportJobState::Completed,
        "GIF export failed: {:?}",
        gif_done.job.detail_message
    );
    let actual_gif = gif_done.job.actual_duration_seconds.unwrap();
    assert!(
        (actual_gif - 2.0).abs() <= 0.5,
        "GIF actual duration {actual_gif} differed too far from 2.0 s"
    );
    assert!(fs::metadata(&gif_dest).unwrap().len() > 0);
    assert_clip_streams(&ffmpeg, &gif_dest, &["v"]);
    assert!(partials_in(root.path()).is_empty());
    assert!(
        fs::read(&source).unwrap() == source_bytes_before,
        "export modified the source"
    );
}

#[test]
fn edited_clip_commands_validate_generation_and_project_frame_steps() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("clip.mov");
    fs::write(&source, b"unchanged").unwrap();
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 8.0);
    fake.publish(|obs| obs.playback.container_fps = Some(24.0), vec![]);
    let view = query_clip_export(&session, None, None, None);
    let steps = view.frame_steps.unwrap();
    assert_eq!(steps.next_start.as_deref(), Some("00:02.041667"));
    assert_eq!(steps.previous_end.as_deref(), Some("00:07.958333"));
    assert!(steps.next_end.is_none());
    let generation = view.source_generation.unwrap();
    let render = |generation: u64, position: u8| {
        serde_json::from_value::<ClipExportAction>(serde_json::json!({
            "render": {
                "source_generation": generation, "start_seconds": 0.25, "end_seconds": 1.25,
                "edits": {"look":"warm", "portrait_position":position, "assume_untagged":false},
                "output": {"preview": {}}
            }
        }))
        .unwrap()
    };
    for (action, expected) in [
        (render(generation.wrapping_add(1), 50), "Media changed"),
        (render(generation, 101), "Crop position"),
    ] {
        let ClipExportActionResult::Rejected { reason } = dispatch_clip_export(&session, action)
        else {
            panic!("invalid edit was accepted")
        };
        assert!(reason.contains(expected), "{reason}");
    }
    assert_eq!(
        query_clip_export(&session, None, None, None).job.state,
        ClipExportJobState::Idle
    );
    assert_eq!(fs::read(&source).unwrap(), b"unchanged");
}

#[cfg(unix)]
#[test]
fn edited_clip_refuses_incomplete_hdr_before_encoding_and_cleans_up() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("hdr.mp4");
    fs::write(&source, b"original").unwrap();
    let dest = root.path().join("export.mp4");
    let marker = root.path().join("encoded");
    let ffmpeg = write_executable_script(
        root.path(),
        "ffmpeg",
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    );
    write_executable_script(
        root.path(),
        "ffprobe",
        r#"#!/bin/sh
echo '{"streams":[{"pix_fmt":"yuv420p","color_transfer":"smpte2084"}]}'
"#,
    );
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 4.0);
    dispatch_clip_export(
        &session,
        ClipExportAction::Configure {
            mode: ClipExporterMode::Executable,
            executable: Some(ffmpeg.to_string_lossy().into_owned()),
        },
    );
    let generation = query_clip_export(&session, None, None, None)
        .source_generation
        .unwrap();
    let action = serde_json::from_value(serde_json::json!({"render":{
        "source_generation":generation, "start_seconds": 0.0, "end_seconds":1.5,
        "edits":{"look":"neutral", "assume_untagged":true},
        "output":{"file":{"audio":"muted","destination":dest}}
    }}))
    .unwrap();
    assert!(matches!(
        dispatch_clip_export(&session, action),
        ClipExportActionResult::Started { .. }
    ));
    let failed = wait_for_export(&session, |v| !v.job.state.is_active());
    assert_eq!(failed.job.state, ClipExportJobState::Failed);
    assert!(failed.job.detail_message.unwrap().contains("HDR"));
    assert!(!marker.exists());
    assert!(!dest.exists());
    assert!(partials_in(root.path()).is_empty());
    assert_eq!(fs::read(&source).unwrap(), b"original");
}

#[test]
fn real_ffmpeg_compares_and_exports_edited_sdr_clip_with_matching_pixels() {
    use crate::clip_export::{ClipRenderOutput, ClipRenderRequest};
    use okp_core::clip_export::{ClipEdits, ClipExporterConfig, ClipLook, discover_ffmpeg};
    use std::process::Command as Process;

    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    if !probe.is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("bars.mp4");
    // Frames 0 and 25 onward are black. A one-frame slip on either edge will
    // therefore change a decoded sample even if the duration stays correct.
    let status = Process::new(&ffmpeg).args([
        "-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "color=c=0x808080:size=320x192:rate=24:duration=3,drawbox=x=0:y=0:w=108:h=ih:color=0x404040:t=fill,drawbox=x=212:y=0:w=108:h=ih:color=0xc0c0c0:t=fill,drawbox=x=0:y=0:w=iw:h=ih:color=black:t=fill:enable='lt(n,1)+gte(n,25)'",
        // FFmpeg 8 takes transfer characteristics and primaries from the filtered frames.
        "-vf", "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
        "-c:v", "libx264", "-threads", "1", "-pix_fmt", "yuv420p", "-colorspace", "bt709",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv",
    ]).arg(&source).status().unwrap();
    assert!(status.success());
    let original = fs::read(&source).unwrap();
    let lut = root.path().join("Quoted ' [a],;hflip.cube");
    let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 0.5\n1 0 0.5\n0 1 0.5\n1 1 0.5\n";
    fs::write(&lut, cube).unwrap();
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 3.0);
    let generation = query_clip_export(&session, None, None, None)
        .source_generation
        .unwrap();
    for (look, position) in [
        (ClipLook::Neutral, 0),
        (ClipLook::Warm, 50),
        (ClipLook::Cool, 50),
        (ClipLook::Custom, 100),
    ] {
        let edits = ClipEdits {
            look,
            portrait_position: Some(position),
            assume_untagged: false,
            cube_path: (look == ClipLook::Custom).then(|| lut.clone()),
        };
        let action = |output| {
            ClipExportAction::Render(ClipRenderRequest {
                source_generation: generation,
                start_seconds: 0.041667,
                end_seconds: 1.041667,
                edits: edits.clone(),
                output,
            })
        };
        assert!(matches!(
            dispatch_clip_export(&session, action(ClipRenderOutput::Preview {})),
            ClipExportActionResult::PreviewStarted { .. }
        ));
        let ready = wait_for_export(&session, |v| !v.job.state.is_active());
        assert_eq!(
            ready.job.state,
            ClipExportJobState::Completed,
            "{:?}",
            ready.job
        );
        assert!(ready.job.destination.is_none());
        let image_path = PathBuf::from(ready.preview_path.unwrap());
        let image = image::open(&image_path).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (768, 216));
        let before = image.get_pixel(192, 108).0;
        assert!(
            before.iter().all(|value| value.abs_diff(128) <= 3),
            "{before:?}"
        );
        let after = image.get_pixel(576, 108).0;
        match look {
            ClipLook::Neutral => assert!(
                after.iter().all(|value| value.abs_diff(64) <= 4),
                "{after:?}"
            ),
            ClipLook::Warm => assert!(after[0] > after[2] + 20, "{after:?}"),
            ClipLook::Cool => assert!(after[2] > after[0] + 16, "{after:?}"),
            ClipLook::Custom => assert!(
                after[0].abs_diff(192) <= 5 && after[2].abs_diff(96) <= 5,
                "{after:?}"
            ),
        }
        let dest = root.path().join(format!("{look:?}.mp4"));
        let output = ClipRenderOutput::File {
            destination: dest.to_string_lossy().into_owned(),
            audio: ClipExportAudio::Muted,
        };
        assert!(matches!(
            dispatch_clip_export(&session, action(output)),
            ClipExportActionResult::Started { .. }
        ));
        let done = wait_for_export(&session, |v| !v.job.state.is_active());
        assert_eq!(
            done.job.state,
            ClipExportJobState::Completed,
            "{:?}",
            done.job
        );
        assert!(!image_path.exists());
        assert!(done.preview_path.is_none());
        let report = Process::new(&probe).args(["-v","error","-show_entries",
            "stream=width,height,color_space,color_transfer,color_primaries,color_range,nb_frames",
            "-of","json"]).arg(&dest).output().unwrap();
        assert!(report.status.success());
        let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
        assert_eq!(report["streams"].as_array().unwrap().len(), 1);
        let stream = &report["streams"][0];
        assert_eq!(stream["width"], 108);
        assert_eq!(stream["height"], 192);
        assert_eq!(stream["nb_frames"], "24");
        assert_eq!(stream["color_range"], "tv");
        for key in ["color_space", "color_transfer", "color_primaries"] {
            assert_eq!(stream[key], "bt709");
        }
        let decoded = Process::new(&ffmpeg)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&dest)
            .args([
                "-vf",
                "scale=in_range=tv:in_color_matrix=bt709:out_range=full,format=rgb24",
                "-threads:v",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let frame_bytes = 108 * 192 * 3;
        assert_eq!(decoded.stdout.len(), frame_bytes * 24);
        let offset = 3 * (96 * 108 + 54);
        for (index, frame) in decoded.stdout.chunks_exact(frame_bytes).enumerate() {
            let pixel = &frame[offset..offset + 3];
            assert!(
                after.iter().zip(pixel).all(|(a, b)| a.abs_diff(*b) <= 5),
                "{look:?} at {index}: {after:?} vs {pixel:?}"
            );
        }
    }
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(fs::read_to_string(&lut).unwrap(), cube);
    assert!(partials_in(root.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn clip_export_off_refuses_unsupported_dolby_vision_before_encoding() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.mov");
    let dest = root.path().join("clip.mp4");
    let marker = root.path().join("encoded");
    fs::write(&source, b"original").unwrap();
    let ffmpeg = write_executable_script(
        root.path(),
        "ffmpeg",
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    );
    write_executable_script(
        root.path(),
        "ffprobe",
        r#"#!/bin/sh
echo '{"streams":[{"codec_name":"hevc","color_transfer":"arib-std-b67","side_data_list":[{"side_data_type":"DOVI configuration record","dv_profile":5}]}]}'
"#,
    );
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 4.0);
    dispatch_clip_export(
        &session,
        ClipExportAction::Configure {
            mode: ClipExporterMode::Executable,
            executable: Some(ffmpeg.to_string_lossy().into_owned()),
        },
    );
    let action = ClipExportAction::Start {
        start_seconds: 0.0,
        end_seconds: 1.5,
        format: ClipExportFormat::VideoClip,
        destination: dest.to_string_lossy().into_owned(),
    };
    assert!(matches!(
        dispatch_clip_export(&session, action),
        ClipExportActionResult::Started { .. }
    ));
    let failed = wait_for_export(&session, |v| !v.job.state.is_active());
    assert_eq!(failed.job.state, ClipExportJobState::Failed);
    assert!(failed.job.detail_message.unwrap().contains("Dolby Vision"));
    assert!(!marker.exists());
    assert!(!dest.exists());
    assert!(partials_in(root.path()).is_empty());
}

fn hdr_export_tools(rotation: bool) -> Option<(PathBuf, PathBuf)> {
    use okp_core::clip_export::{ClipExporterConfig, discover_ffmpeg};
    use std::process::Command as Process;

    let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default())?;
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let supports = |topic: &str, feature: &str| {
        let help = Process::new(&ffmpeg)
            .args(["-hide_banner", "-h", topic])
            .output()
            .unwrap();
        String::from_utf8_lossy(&help.stdout).contains(feature)
    };
    if !probe.is_file()
        || !supports("encoder=libx265", "yuv420p10le")
        || !supports("filter=zscale", "Filter zscale")
        || !supports("filter=tonemap", "Filter tonemap")
        || (rotation && !supports("full", "-display_rotation"))
    {
        eprintln!(
            "Skipping HDR fixture: missing ffprobe, Main 10 x265, zscale, tonemap or required rotation support."
        );
        return None;
    }
    Some((ffmpeg, probe))
}

#[test]
fn real_ffmpeg_clip_export_maps_hdr10_mkv_to_sdr_with_look_off() {
    use crate::clip_export::{ClipRenderOutput, ClipRenderRequest};
    use okp_core::clip_export::ClipEdits;
    use std::process::Command as Process;

    let Some((ffmpeg, probe)) = hdr_export_tools(false) else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("pq.mkv");
    // Three neutral patches in limited-range ST 2084: black, 100 and 1000 nits.
    // The non-multiple-of-16 height exercises the HEVC conformance crop.
    let status = Process::new(&ffmpeg).args([
        "-nostdin", "-v", "error", "-f", "lavfi", "-i", "color=s=1920x1038:r=4:d=2",
        "-vf", concat!(
            "format=yuv420p10le,geq=lum='if(lt(X,W/3),64,if(gt(X,2*W/3),723,509))':cb=512:cr=512,",
            "setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc"
        ),
        "-c:v", "libx265", "-preset", "ultrafast", "-threads", "1", "-pix_fmt", "yuv420p10le",
        "-x265-params", "pools=none:frame-threads=1:log-level=error:lossless=1:max-cll=1000,400",
        "-color_range", "tv", "-colorspace", "bt2020nc", "-color_trc", "smpte2084", "-color_primaries", "bt2020",
    ]).arg(&source).status().unwrap();
    assert!(status.success());
    let original = fs::read(&source).unwrap();
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 2.0);
    let generation = query_clip_export(&session, None, None, None)
        .source_generation
        .unwrap();
    let completed = || {
        let view = wait_for_export(&session, |v| !v.job.state.is_active());
        assert_eq!(
            view.job.state,
            ClipExportJobState::Completed,
            "{:?}",
            view.job
        );
        view
    };
    let preview = ClipExportAction::Render(ClipRenderRequest {
        source_generation: generation,
        start_seconds: 0.5,
        end_seconds: 1.5,
        edits: ClipEdits::NEUTRAL,
        output: ClipRenderOutput::Preview {},
    });
    assert!(matches!(
        dispatch_clip_export(&session, preview),
        ClipExportActionResult::PreviewStarted { .. }
    ));
    let preview = image::open(completed().preview_path.unwrap())
        .unwrap()
        .into_rgb8();
    let center = preview.get_pixel(192, 108).0;
    // Hable(100 / 100) / Hable(1000 / 100) = 0.312. zimg's display-referred
    // BT.709 uses the inverse BT.1886 EOTF: 255 * 0.312^(1/2.4) ≈ 157.
    assert!(center.iter().all(|v| v.abs_diff(157) <= 5), "{center:?}");
    assert_eq!(center, preview.get_pixel(576, 108).0);

    let dest = root.path().join("off.mp4");
    let export = ClipExportAction::Start {
        start_seconds: 0.5,
        end_seconds: 1.5,
        format: ClipExportFormat::VideoClip,
        destination: dest.to_string_lossy().into_owned(),
    };
    assert!(matches!(
        dispatch_clip_export(&session, export),
        ClipExportActionResult::Started { .. }
    ));
    completed();
    let report = Process::new(&probe).args(["-v","error","-select_streams","v:0","-show_entries",
        "stream=width,height,codec_name,pix_fmt,color_space,color_transfer,color_primaries,color_range:stream_side_data=side_data_type:frame_side_data=side_data_type",
        "-of","json"]).arg(&dest).output().unwrap();
    assert!(report.status.success());
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    let stream = &report["streams"][0];
    assert_eq!(stream["width"], 1920);
    assert_eq!(stream["height"], 1038);
    assert_eq!(stream["codec_name"], "h264");
    assert_eq!(stream["pix_fmt"], "yuv420p");
    assert_eq!(stream["color_range"], "tv");
    for key in ["color_space", "color_transfer", "color_primaries"] {
        assert_eq!(stream[key], "bt709");
    }
    for kind in ["Content light", "Mastering display", "DOVI"] {
        assert!(!report.to_string().contains(kind), "{report}");
    }
    let decoded = Process::new(&ffmpeg)
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(&dest)
        .args([
            "-vf",
            "scale=192:104:in_range=tv:in_color_matrix=bt709:out_range=full,format=rgb24",
            "-threads:v",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(decoded.status.success());
    let frame_size = 192 * 104 * 3;
    assert_eq!(decoded.stdout.len(), 4 * frame_size);
    for frame in decoded.stdout.chunks_exact(frame_size) {
        let pixel = |x: usize| &frame[3 * (52 * 192 + x)..][..3];
        assert!(pixel(32).iter().all(|v| *v <= 5), "{:?}", pixel(32));
        assert!(
            pixel(96)
                .iter()
                .zip(center)
                .all(|(a, b)| a.abs_diff(b) <= 5),
            "{:?}",
            pixel(96)
        );
        assert!(pixel(160).iter().all(|v| *v >= 245), "{:?}", pixel(160));
    }
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn real_ffmpeg_clip_export_maps_rotated_hlg_to_sdr_before_warm_or_off() {
    use crate::clip_export::{ClipRenderOutput, ClipRenderRequest};
    use okp_core::clip_export::{ClipEdits, ClipLook};
    use std::process::Command as Process;

    let Some((ffmpeg, probe)) = hdr_export_tools(true) else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let raw = root.path().join("bars.mp4");
    let source = root.path().join("rotated.mov");
    // After a counterclockwise quarter turn: saturated BT.2020 red, gray, black.
    // Merely tagging the red as Rec.709 leaves a large green component.
    let status = Process::new(&ffmpeg).args([
        "-nostdin","-v","error","-f","lavfi","-i","color=s=192x108:r=8:d=2",
        "-vf",concat!(
            "format=yuv420p10le,geq=lum='if(lt(X,W/3),64,if(gt(X,2*W/3),508,589))':",
            "cb='if(gt(X,2*W/3),430,512)':cr='if(gt(X,2*W/3),736,512)',",
            "setparams=range=tv:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc"
        ),
        "-c:v","libx265","-preset","ultrafast","-threads","1","-pix_fmt","yuv420p10le",
        "-x265-params","pools=none:frame-threads=1:log-level=error:lossless=1",
        "-color_range","tv","-colorspace","bt2020nc","-color_trc","arib-std-b67","-color_primaries","bt2020",
    ]).arg(&raw).status().unwrap();
    assert!(status.success());
    let status = Process::new(&ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-display_rotation:v:0",
            "90",
            "-i",
        ])
        .arg(&raw)
        .args(["-c", "copy", "-tag:v", "hvc1"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(status.success());
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 2.0);
    let generation = query_clip_export(&session, None, None, None)
        .source_generation
        .unwrap();
    let warm = |output| {
        ClipExportAction::Render(ClipRenderRequest {
            source_generation: generation,
            start_seconds: 0.0,
            end_seconds: 1.0,
            edits: ClipEdits {
                look: ClipLook::Warm,
                portrait_position: Some(50),
                ..ClipEdits::NEUTRAL
            },
            output,
        })
    };
    let completed = || {
        let view = wait_for_export(&session, |v| !v.job.state.is_active());
        assert_eq!(
            view.job.state,
            ClipExportJobState::Completed,
            "{:?}",
            view.job
        );
        view
    };
    assert!(matches!(
        dispatch_clip_export(&session, warm(ClipRenderOutput::Preview {})),
        ClipExportActionResult::PreviewStarted { .. }
    ));
    let preview = image::open(completed().preview_path.unwrap())
        .unwrap()
        .into_rgb8();
    let before = preview.get_pixel(192, 108).0;
    let after = preview.get_pixel(576, 108).0;
    assert!(before.iter().all(|v| v.abs_diff(149) <= 10), "{before:?}");
    assert!(after[0] > after[2] + 20, "{after:?}");
    for (name, reference) in [("off.mp4", before), ("warm.mp4", after)] {
        let path = root.path().join(name);
        let destination = path.to_string_lossy().into_owned();
        let action = if name == "off.mp4" {
            ClipExportAction::Start {
                start_seconds: 0.0,
                end_seconds: 1.0,
                format: ClipExportFormat::VideoClip,
                destination,
            }
        } else {
            warm(ClipRenderOutput::File {
                destination,
                audio: ClipExportAudio::Muted,
            })
        };
        assert!(matches!(
            dispatch_clip_export(&session, action),
            ClipExportActionResult::Started { .. }
        ));
        completed();
        let report = Process::new(&probe).args(["-v","error","-show_entries",
            "stream=width,height,pix_fmt,color_space,color_transfer,color_primaries,color_range:stream_side_data=side_data_type",
            "-of","json"]).arg(&path).output().unwrap();
        assert!(report.status.success());
        let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
        let stream = &report["streams"][0];
        assert_eq!(stream["width"], 108);
        assert_eq!(stream["height"], 192);
        assert_eq!(stream["pix_fmt"], "yuv420p");
        assert_eq!(stream["color_range"], "tv");
        for key in ["color_space", "color_transfer", "color_primaries"] {
            assert_eq!(stream[key], "bt709");
        }
        assert!(
            stream["side_data_list"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "{stream}"
        );
        let frame = Process::new(&ffmpeg)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&path)
            .args([
                "-vf",
                "scale=in_range=tv:in_color_matrix=bt709:out_range=full,format=rgb24",
                "-frames:v",
                "1",
                "-threads:v",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(frame.status.success());
        let image = image::RgbImage::from_raw(108, 192, frame.stdout).unwrap();
        let red = image.get_pixel(54, 32).0;
        assert!(red[0] > 190 && red[1] < 65, "{name} red: {red:?}");
        let gray = image.get_pixel(54, 96).0;
        assert!(
            gray.iter().zip(reference).all(|(a, b)| a.abs_diff(b) <= 5),
            "{name} {gray:?} vs {reference:?}"
        );
        assert!(image.get_pixel(54, 160).0.iter().all(|v| *v <= 5));
    }
}

#[test]
fn clip_export_projects_editable_labels_during_range_selection() {
    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    let source = tempfile::NamedTempFile::new().unwrap();
    open_loaded_local(&session, &fake, source.path(), 120.0);
    let executable = std::env::current_exe().unwrap();
    dispatch_clip_export(
        &session,
        ClipExportAction::Configure {
            mode: ClipExporterMode::Executable,
            executable: Some(executable.to_string_lossy().into_owned()),
        },
    );
    let view = query_clip_export(&session, Some("65.041667"), Some("65.5"), None);
    assert!(!view.range_ready);
    assert_eq!(view.evaluated_start_label.as_deref(), Some("01:05.041667"));
    assert_eq!(view.evaluated_end_label.as_deref(), Some("01:05.5"));
    let corrected = query_clip_export(&session, Some("65.041667"), Some("70"), None);
    assert!(corrected.range_ready);
    assert_eq!(corrected.evaluated_end_label.as_deref(), Some("01:10"));
}
