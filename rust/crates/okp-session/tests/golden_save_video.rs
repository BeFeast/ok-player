//! The wire format of the `save_video` command, reply, query, and event documents,
//! pinned by `fixtures/save_video/*.json`. Each Rust value must serialise to exactly
//! its fixture and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, DispatchReply, DispatchResult, Event, EventBatch, Query,
    QueryEnvelope, QueryReply, QueryResult, SaveVideoAction, SaveVideoActionResult, SaveVideoEvent,
    SaveVideoPhase, SaveVideoView,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/save_video")
}

const CHECKED: &[&str] = &[
    "command-prepare.json",
    "command-confirm-destination.json",
    "command-dismiss-picker.json",
    "command-cancel.json",
    "query-save-video.json",
    "query-reply-save-video.json",
    "reply-prepared.json",
    "reply-started.json",
    "reply-choose-again.json",
    "reply-done.json",
    "reply-unavailable.json",
    "events-save-video.json",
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

#[test]
fn every_save_video_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/save_video directory exists")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}

#[test]
fn save_video_commands_queries_replies_and_events_match_golden_fixtures() {
    golden(
        "command-prepare.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SaveVideo {
                action: SaveVideoAction::Prepare {
                    source_url: Some("https://www.youtube.com/watch?v=oksave1".to_owned()),
                    title: Some("Public Sample".to_owned()),
                },
            },
        },
    );
    golden(
        "command-confirm-destination.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SaveVideo {
                action: SaveVideoAction::ConfirmDestination {
                    job_id: 1,
                    path: "/Users/example/Movies/Public Sample.mkv".to_owned(),
                },
            },
        },
    );
    golden(
        "command-dismiss-picker.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SaveVideo {
                action: SaveVideoAction::DismissPicker {
                    job_id: 1,
                    error: None,
                },
            },
        },
    );
    golden(
        "command-cancel.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SaveVideo {
                action: SaveVideoAction::Cancel { job_id: Some(1) },
            },
        },
    );
    golden(
        "query-save-video.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::SaveVideo {},
        },
    );
    golden(
        "query-reply-save-video.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::SaveVideo {
                state: SaveVideoView {
                    phase: SaveVideoPhase::Downloading,
                    job_id: Some(1),
                    original_url: Some("https://www.youtube.com/watch?v=oksave1".to_owned()),
                    title: Some("Public Sample".to_owned()),
                    suggested_filename: Some("Public Sample.mkv".to_owned()),
                    required_extension: Some("mkv".to_owned()),
                    target_path: Some("/Users/example/Movies/Public Sample.mkv".to_owned()),
                    stage_label: Some("Downloading video… 45%".to_owned()),
                    progress_fraction: Some(0.45),
                    percent: Some(45),
                    downloaded_bytes: 45_000,
                    total_bytes: Some(100_000),
                    can_cancel: true,
                    from_cache: false,
                    current_saved_path: None,
                },
            },
        },
    );
    golden(
        "reply-prepared.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::SaveVideo {
                result: SaveVideoActionResult::Prepared {
                    job_id: 1,
                    original_url: "https://www.youtube.com/watch?v=oksave1".to_owned(),
                    title: "Public Sample".to_owned(),
                    suggested_filename: "Public Sample.mkv".to_owned(),
                    required_extension: "mkv".to_owned(),
                    from_cache: false,
                },
            },
        },
    );
    golden(
        "reply-started.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::SaveVideo {
                result: SaveVideoActionResult::Started { job_id: 1 },
            },
        },
    );
    golden(
        "reply-choose-again.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::SaveVideo {
                result: SaveVideoActionResult::ChooseAgain {
                    job_id: 1,
                    message: "Choose a .mkv name for this video".to_owned(),
                    suggested_filename: "Public Sample.mkv".to_owned(),
                    required_extension: "mkv".to_owned(),
                },
            },
        },
    );
    golden(
        "reply-done.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::SaveVideo {
                result: SaveVideoActionResult::Done {},
            },
        },
    );
    golden(
        "reply-unavailable.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::SaveVideo {
                result: SaveVideoActionResult::Unavailable {
                    message: "Save video is only available for online videos".to_owned(),
                },
            },
        },
    );
    golden(
        "events-save-video.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![
                Event::SaveVideo {
                    event: SaveVideoEvent::Progress {
                        job_id: 1,
                        phase: SaveVideoPhase::Downloading,
                        title: "Public Sample".to_owned(),
                        target_path: "/Users/example/Movies/Public Sample.mkv".to_owned(),
                        stage_label: "Downloading video… 45%".to_owned(),
                        progress_fraction: Some(0.45),
                        percent: Some(45),
                        downloaded_bytes: 45_000,
                        total_bytes: Some(100_000),
                        can_cancel: true,
                    },
                },
                Event::SaveVideo {
                    event: SaveVideoEvent::ChooseAgain {
                        job_id: 1,
                        message: "A file appeared there; choose another name".to_owned(),
                        suggested_filename: "Public Sample.mkv".to_owned(),
                        required_extension: "mkv".to_owned(),
                    },
                },
                Event::SaveVideo {
                    event: SaveVideoEvent::Saved {
                        job_id: 1,
                        original_url: "https://www.youtube.com/watch?v=oksave1".to_owned(),
                        path: "/Users/example/Movies/Public Sample.mkv".to_owned(),
                        display_path: "/Users/example/Movies/Public Sample.mkv".to_owned(),
                        extension: "mkv".to_owned(),
                        bytes: 100_000,
                        recorded_mapping: true,
                        notice: "Video saved to Public Sample.mkv".to_owned(),
                    },
                },
                Event::SaveVideo {
                    event: SaveVideoEvent::Canceled {
                        job_id: 2,
                        message: "Save canceled".to_owned(),
                    },
                },
                Event::SaveVideo {
                    event: SaveVideoEvent::Dismissed { job_id: 3 },
                },
                Event::SaveVideo {
                    event: SaveVideoEvent::Failed {
                        job_id: 4,
                        message: "yt-dlp download failed with exit status: 1".to_owned(),
                    },
                },
            ],
        },
    );
}
