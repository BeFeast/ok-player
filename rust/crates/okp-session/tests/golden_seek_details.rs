//! The wire format of the `seek_details` command, reply, query, and event documents,
//! pinned by `fixtures/seek_details/*.json`. Each Rust value must serialise to exactly
//! its fixture and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_core::ab_loop::{AbLoopMarkKind, AbLoopMarker, AbLoopRegion};
use okp_core::seek_preview::PreviewCapability;
use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    AbLoopView, Command, CommandEnvelope, DispatchReply, DispatchResult, Event, EventBatch, Query,
    QueryEnvelope, QueryReply, QueryResult, SeekDetailsAction, SeekDetailsActionResult,
    SeekDetailsView, SeekPreviewView,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seek_details")
}

const CHECKED: &[&str] = &[
    "command-frame-step.json",
    "command-go-to-time.json",
    "command-toggle-ab-loop.json",
    "command-clear-ab-loop.json",
    "command-copy-current-time.json",
    "command-clear-preview-hover.json",
    "reply-stepped.json",
    "reply-jumped.json",
    "reply-invalid-timecode.json",
    "reply-copied-time.json",
    "reply-ab-loop-updated.json",
    "reply-cleared.json",
    "reply-unavailable.json",
    "query-seek-details.json",
    "query-reply-seek-details.json",
    "query-seek-preview.json",
    "query-reply-seek-preview.json",
    "events-seek-details.json",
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

fn command(action: SeekDetailsAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::SeekDetails { action },
    }
}

fn reply(result: SeekDetailsActionResult) -> DispatchReply {
    DispatchReply {
        schema_version: SCHEMA_VERSION,
        result: DispatchResult::SeekDetails { result },
    }
}

fn sample_ab_loop() -> AbLoopView {
    AbLoopView {
        a: Some(4.0),
        b: Some(12.0),
        active: true,
        looping: true,
        a_label: Some("00:04".to_owned()),
        b_label: Some("00:12".to_owned()),
        indicator: Some("A–B 00:04–00:12".to_owned()),
        markers: vec![
            AbLoopMarker {
                time: 4.0,
                fraction: 0.2,
                kind: AbLoopMarkKind::Start,
                label: "A".to_owned(),
            },
            AbLoopMarker {
                time: 12.0,
                fraction: 0.6,
                kind: AbLoopMarkKind::End,
                label: "B".to_owned(),
            },
        ],
        region: Some(AbLoopRegion {
            start_fraction: 0.2,
            end_fraction: 0.6,
        }),
        clip_export_ready: true,
    }
}

#[test]
fn every_seek_details_command_and_reply_matches_its_fixture() {
    golden(
        "command-frame-step.json",
        command(SeekDetailsAction::FrameStep { forward: true }),
    );
    golden(
        "command-go-to-time.json",
        command(SeekDetailsAction::GoToTime {
            text: "1:30".to_owned(),
        }),
    );
    golden(
        "command-toggle-ab-loop.json",
        command(SeekDetailsAction::ToggleAbLoop {}),
    );
    golden(
        "command-clear-ab-loop.json",
        command(SeekDetailsAction::ClearAbLoop {}),
    );
    golden(
        "command-copy-current-time.json",
        command(SeekDetailsAction::CopyCurrentTime {}),
    );
    golden(
        "command-clear-preview-hover.json",
        command(SeekDetailsAction::ClearPreviewHover {}),
    );

    golden(
        "reply-stepped.json",
        reply(SeekDetailsActionResult::Stepped {
            target: 5.041666666666667,
            readout: "00:05 · Frame 121".to_owned(),
        }),
    );
    golden(
        "reply-jumped.json",
        reply(SeekDetailsActionResult::Jumped {
            target: 90.0,
            readout: "01:30 · Frame 2160".to_owned(),
        }),
    );
    golden(
        "reply-invalid-timecode.json",
        reply(SeekDetailsActionResult::InvalidTimecode {
            message: "Enter a valid timecode".to_owned(),
        }),
    );
    golden(
        "reply-copied-time.json",
        reply(SeekDetailsActionResult::CopiedTime {
            text: "1:30".to_owned(),
            readout: "Copied 1:30".to_owned(),
        }),
    );
    golden(
        "reply-ab-loop-updated.json",
        reply(SeekDetailsActionResult::AbLoopUpdated {
            ab_loop: Box::new(sample_ab_loop()),
            notice: Some("A-B loop: 00:04 - 00:12".to_owned()),
        }),
    );
    golden(
        "reply-cleared.json",
        reply(SeekDetailsActionResult::Cleared {}),
    );
    golden(
        "reply-unavailable.json",
        reply(SeekDetailsActionResult::Unavailable {
            message: "Open media first".to_owned(),
        }),
    );
}

#[test]
fn seek_details_queries_and_events_match_fixtures() {
    golden(
        "query-seek-details.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::SeekDetails {},
        },
    );
    golden(
        "query-reply-seek-details.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::SeekDetails {
                view: SeekDetailsView {
                    has_media: true,
                    seekable: true,
                    live_unknown_duration: false,
                    position: Some(5.0),
                    duration: Some(20.0),
                    container_fps: Some(24.0),
                    current_frame: Some(120),
                    current_readout: Some("00:05 · Frame 120".to_owned()),
                    copy_time_text: Some("0:05".to_owned()),
                    go_to_time_initial: "0:05".to_owned(),
                    go_to_time_hint: "Duration 0:20".to_owned(),
                    preview_capability: PreviewCapability::LocalThumbnail,
                    source_generation: 3,
                    ab_loop: sample_ab_loop(),
                },
            },
        },
    );
    golden(
        "query-seek-preview.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::SeekPreview { fraction: 0.75 },
        },
    );
    golden(
        "query-reply-seek-preview.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::SeekPreview {
                preview: SeekPreviewView {
                    visible: true,
                    capability: PreviewCapability::LocalThumbnail,
                    source_generation: 3,
                    fraction: 0.75,
                    time: 15.0,
                    time_label: "00:15".to_owned(),
                    chapter_index: Some(2),
                    chapter_title: Some("The Confrontation".to_owned()),
                    thumbnail_time: Some(15.0),
                    thumbnail_key: Some("g3:t15000".to_owned()),
                    thumbnail_ready: true,
                },
            },
        },
    );
    golden(
        "events-seek-details.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![
                Event::SeekDetailsChanged {},
                Event::SeekPreviewReady {
                    key: "g3:t15000".to_owned(),
                    source_generation: 3,
                },
            ],
        },
    );
}

#[test]
fn every_seek_details_fixture_is_covered() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/seek_details exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
