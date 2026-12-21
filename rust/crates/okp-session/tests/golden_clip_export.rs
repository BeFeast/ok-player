//! The wire format of `clip_export` command, reply, query, and event documents,
//! pinned by `fixtures/clip_export/*.json`.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::clip_export::ClipExportAudio;
use okp_session::protocol::{
    ClipExportAction, ClipExportActionResult, ClipExportFormat, ClipExportJobState,
    ClipExportJobView, ClipExportView, ClipExporterMode, Command, CommandEnvelope, DispatchReply,
    DispatchResult, Event, EventBatch, Query, QueryEnvelope, QueryReply, QueryResult,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip_export")
}

const CHECKED: &[&str] = &[
    "command-configure.json",
    "command-start.json",
    "command-cancel.json",
    "command-dismiss.json",
    "reply-configured.json",
    "reply-started.json",
    "reply-cancelling.json",
    "reply-dismissed.json",
    "reply-rejected.json",
    "query-clip-export.json",
    "query-reply-clip-export.json",
    "events-clip-export.json",
];

fn golden<T>(name: &str, expected: T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    assert!(CHECKED.contains(&name), "{name} is missing from CHECKED");
    let path = fixtures_dir().join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{name}: {error}"));
    let document: Value =
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name} is not JSON: {error}"));
    assert_eq!(
        serde_json::to_value(&expected).expect("protocol values serialise"),
        document,
        "{name}: the Rust value no longer serialises to the fixture"
    );
    let decoded: T = serde_json::from_value(document)
        .unwrap_or_else(|error| panic!("{name} no longer decodes: {error}"));
    assert_eq!(decoded, expected, "{name}: decoding changed the value");
}

fn command(action: ClipExportAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::ClipExport { action },
    }
}

fn reply(result: ClipExportActionResult) -> DispatchReply {
    DispatchReply {
        schema_version: SCHEMA_VERSION,
        result: DispatchResult::ClipExport { result },
    }
}

#[test]
fn every_clip_export_command_and_reply_matches_its_fixture() {
    golden(
        "command-configure.json",
        command(ClipExportAction::Configure {
            mode: ClipExporterMode::Executable,
            executable: Some("/usr/local/bin/ffmpeg".to_owned()),
        }),
    );
    golden(
        "command-start.json",
        command(ClipExportAction::Start {
            start_seconds: 2.0,
            end_seconds: 5.0,
            format: ClipExportFormat::VideoClip,
            destination: "/Users/example/Movies/Demo Clip 00-02 to 00-05.mp4".to_owned(),
        }),
    );
    golden("command-cancel.json", command(ClipExportAction::Cancel {}));
    golden(
        "command-dismiss.json",
        command(ClipExportAction::Dismiss {}),
    );

    golden(
        "reply-configured.json",
        reply(ClipExportActionResult::Configured {}),
    );
    golden(
        "reply-started.json",
        reply(ClipExportActionResult::Started {
            job_id: 1,
            destination: "/Users/example/Movies/Demo Clip 00-02 to 00-05.mp4".to_owned(),
            requested_duration_seconds: 3.0,
        }),
    );
    golden(
        "reply-cancelling.json",
        reply(ClipExportActionResult::Cancelling { job_id: 1 }),
    );
    golden(
        "reply-dismissed.json",
        reply(ClipExportActionResult::Dismissed {}),
    );
    golden(
        "reply-rejected.json",
        reply(ClipExportActionResult::Rejected {
            reason:
                "Live streams cannot be exported as clips: they have no fixed timeline to cut from."
                    .to_owned(),
        }),
    );
}

#[test]
fn explicit_mp4_audio_has_its_own_command_and_only_accepts_named_choices() {
    let mut document: Value = serde_json::from_str(
        &fs::read_to_string(fixtures_dir().join("command-start.json")).unwrap(),
    )
    .unwrap();
    let action = &mut document["command"]["clip_export"]["action"];
    let old = action.as_object_mut().unwrap().remove("start").unwrap();
    action["start_with_audio"] = old;
    assert!(serde_json::from_value::<CommandEnvelope>(document.clone()).is_err());
    for (name, audio) in [
        ("original", ClipExportAudio::Original),
        ("muted", ClipExportAudio::Muted),
    ] {
        document["command"]["clip_export"]["action"]["start_with_audio"]["audio"] = name.into();
        let envelope: CommandEnvelope = serde_json::from_value(document.clone()).unwrap();
        assert!(matches!(
            &envelope.command,
            Command::ClipExport {
                action: ClipExportAction::StartWithAudio { audio: choice, .. }
            } if *choice == audio
        ));
        assert_eq!(serde_json::to_value(envelope).unwrap(), document);
    }
    document["command"]["clip_export"]["action"]["start_with_audio"]["audio"] = 2.into();
    assert!(serde_json::from_value::<CommandEnvelope>(document).is_err());
}

#[test]
fn clip_export_queries_and_events_match_fixtures() {
    golden(
        "query-clip-export.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::ClipExport {
                start_text: Some("00:02".to_owned()),
                end_text: Some("00:05".to_owned()),
                format: Some(ClipExportFormat::VideoClip),
            },
        },
    );
    golden(
        "query-reply-clip-export.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::ClipExport {
                view: ClipExportView {
                    source_generation: None,
                    frame_steps: None,
                    preview_path: None,
                    source_eligible: true,
                    source_reason: None,
                    ffmpeg_available: true,
                    source_title: Some("Demo Clip".to_owned()),
                    source_duration: Some(18.0),
                    ab_loop_start: Some(2.0),
                    ab_loop_end: Some(5.0),
                    default_start: Some(2.0),
                    default_end: Some(5.0),
                    default_start_label: "00:02".to_owned(),
                    default_end_label: "00:05".to_owned(),
                    evaluated_start_seconds: Some(2.0),
                    evaluated_end_seconds: Some(5.0),
                    evaluated_start_label: None,
                    evaluated_end_label: None,
                    range_ready: true,
                    range_reason: "Ready to export (3.0 s)".to_owned(),
                    requested_duration_seconds: Some(3.0),
                    requested_duration_label: Some("3.0 s".to_owned()),
                    suggested_filename: "Demo Clip 00-02 to 00-05.mp4".to_owned(),
                    format: ClipExportFormat::VideoClip,
                    job: ClipExportJobView {
                        state: ClipExportJobState::Completed,
                        job_id: Some(1),
                        format: Some(ClipExportFormat::VideoClip),
                        destination: Some(
                            "/Users/example/Movies/Demo Clip 00-02 to 00-05.mp4".to_owned(),
                        ),
                        requested_start_seconds: Some(2.0),
                        requested_end_seconds: Some(5.0),
                        requested_duration_seconds: Some(3.0),
                        actual_duration_seconds: Some(3.04),
                        output_bytes: Some(131072),
                        progress_fraction: Some(1.0),
                        progress_percent: Some(100),
                        status_label: "Exported 3.0 s clip".to_owned(),
                        detail_message: Some(
                            "Actual duration 3.04 s (requested 3.00 s)".to_owned(),
                        ),
                        can_cancel: false,
                    },
                },
            },
        },
    );
    golden(
        "events-clip-export.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![Event::ClipExportChanged {}],
        },
    );
}

#[test]
fn every_clip_export_fixture_is_covered() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/clip_export exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
