use super::*;
use crate::protocol::{
    ClipExportAction, ClipExportActionResult, ClipExportFormat, ClipExportJobState, ClipExportView,
    ClipExporterMode, SeekDetailsAction,
};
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
    assert!(idle.source_reason.unwrap().contains("local media"));

    // 2. Network stream explains why export is unavailable.
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: MediaSource {
                kind: SourceKind::Url,
                location: "https://example.test/stream.mp4".to_owned(),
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
            obs.playback.duration = Some(30.0);
            obs.playback.time_pos = Some(4.0);
            obs.playback.paused = false;
        },
        vec![MpvEvent::FileLoaded {
            video_dimensions: None,
        }],
    );
    let net_view = query_clip_export(&session, Some("00:02"), Some("00:05"), None);
    assert!(!net_view.source_eligible);
    assert!(!net_view.range_ready);
    assert!(
        net_view
            .source_reason
            .as_deref()
            .unwrap()
            .contains("Network streams")
    );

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
        ClipExportAction::Start {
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

#[test]
fn real_ffmpeg_exports_mp4_and_gif_with_verified_actual_duration() {
    let config = okp_core::clip_export::ClipExporterConfig::default();
    let Some(ffmpeg) = okp_core::clip_export::discover_ffmpeg(&config) else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("real-source.mkv");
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
            "-map",
            "0:v",
            "-map",
            "1:a",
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
    let source_bytes_before = fs::metadata(&source).unwrap().len();

    let fake = Arc::new(FakeState::default());
    let session = Session::with_engine(Box::new(FakeEngine(Arc::clone(&fake))));
    open_loaded_local(&session, &fake, &source, 8.0);

    // 1. Export 3.0 s VideoClip (MP4)
    let mp4_dest = root.path().join("real-clip.mp4");
    assert!(matches!(
        dispatch_clip_export(
            &session,
            ClipExportAction::Start {
                start_seconds: 2.0,
                end_seconds: 5.0,
                format: ClipExportFormat::VideoClip,
                destination: mp4_dest.to_string_lossy().into_owned(),
            },
        ),
        ClipExportActionResult::Started { .. }
    ));
    let mp4_done = wait_for_export(&session, |v| {
        matches!(
            v.job.state,
            ClipExportJobState::Completed | ClipExportJobState::Failed
        )
    });
    assert_eq!(
        mp4_done.job.state,
        ClipExportJobState::Completed,
        "MP4 export failed: {:?}",
        mp4_done.job.detail_message
    );
    let actual_mp4 = mp4_done.job.actual_duration_seconds.unwrap();
    assert!(
        (actual_mp4 - 3.0).abs() <= 0.5,
        "MP4 actual duration {actual_mp4} differed too far from 3.0 s"
    );
    assert!(fs::metadata(&mp4_dest).unwrap().len() > 0);
    assert!(partials_in(root.path()).is_empty());

    // 2. Export 2.0 s AnimatedGif (GIF)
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
    assert!(partials_in(root.path()).is_empty());
    assert_eq!(fs::metadata(&source).unwrap().len(), source_bytes_before);
}
