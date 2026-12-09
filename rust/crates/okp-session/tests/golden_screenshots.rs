//! The wire format of the `screenshot` command, reply, query, and event documents,
//! pinned by `fixtures/screenshots/*.json`. Each Rust value must serialise to exactly
//! its fixture and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

use okp_core::screenshot::ScreenshotMode;
use okp_core::settings::ScreenshotFormat;
use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, DispatchReply, DispatchResult, Event, EventBatch, Query,
    QueryEnvelope, QueryReply, QueryResult, ScreenshotAction, ScreenshotActionResult,
    ScreenshotEvent, ScreenshotSettingsView,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/screenshots")
}

const CHECKED: &[&str] = &[
    "command-save-clean.json",
    "command-save-with-subtitles.json",
    "command-copy-frame.json",
    "command-consume-clipboard.json",
    "command-set-settings.json",
    "query-screenshot-settings.json",
    "query-reply-screenshot-settings.json",
    "reply-started.json",
    "reply-done.json",
    "reply-unavailable.json",
    "events-screenshots.json",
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
fn every_screenshot_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/screenshots directory exists")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}

#[test]
fn screenshot_commands_queries_replies_and_events_match_golden_fixtures() {
    golden(
        "command-save-clean.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Screenshot {
                action: ScreenshotAction::SaveClean {},
            },
        },
    );
    golden(
        "command-save-with-subtitles.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Screenshot {
                action: ScreenshotAction::SaveWithSubtitles {},
            },
        },
    );
    golden(
        "command-copy-frame.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Screenshot {
                action: ScreenshotAction::CopyFrame {},
            },
        },
    );
    golden(
        "command-consume-clipboard.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Screenshot {
                action: ScreenshotAction::ConsumeClipboard {
                    request_id: 4_611_686_018_427_387_905,
                },
            },
        },
    );
    golden(
        "command-set-settings.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Screenshot {
                action: ScreenshotAction::SetSettings {
                    format: Some(ScreenshotFormat::Jpeg),
                    directory: Some("/Users/example/Pictures/Captures".to_owned()),
                    reset_directory: false,
                },
            },
        },
    );

    golden(
        "query-screenshot-settings.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::ScreenshotSettings {},
        },
    );

    let default_view = ScreenshotSettingsView::from_store_with_default(
        None,
        Path::new("/Users/example/Pictures/OK Player"),
    );
    golden(
        "query-reply-screenshot-settings.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::ScreenshotSettings {
                settings: default_view.clone(),
            },
        },
    );

    golden(
        "reply-started.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::Screenshot {
                result: ScreenshotActionResult::Started {
                    request_id: 4_611_686_018_427_387_905,
                },
            },
        },
    );

    let custom_view = ScreenshotSettingsView {
        format: ScreenshotFormat::Jpeg,
        available_formats: default_view.available_formats,
        configured_directory: Some("/Users/example/Pictures/Captures".to_owned()),
        effective_directory: "/Users/example/Pictures/Captures".to_owned(),
        default_directory: "/Users/example/Pictures/OK Player".to_owned(),
        can_reset_directory: true,
    };
    golden(
        "reply-done.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::Screenshot {
                result: ScreenshotActionResult::Done {
                    settings: custom_view,
                },
            },
        },
    );

    golden(
        "reply-unavailable.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::Screenshot {
                result: ScreenshotActionResult::Unavailable {
                    message: "Open media first".to_owned(),
                },
            },
        },
    );

    golden(
        "events-screenshots.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![
                Event::Screenshot {
                    event: ScreenshotEvent::CaptureDispatched {
                        request_id: 4_611_686_018_427_387_905,
                    },
                },
                Event::Screenshot {
                    event: ScreenshotEvent::Saved {
                        request_id: 4_611_686_018_427_387_905,
                        path: "/Users/example/Pictures/OK Player/clip-00m04s-1700000000000.png"
                            .to_owned(),
                        path_bytes: None,
                        display_path:
                            "/Users/example/Pictures/OK Player/clip-00m04s-1700000000000.png"
                                .to_owned(),
                        mode: ScreenshotMode::WithSubtitles,
                        format: ScreenshotFormat::Png,
                    },
                },
                Event::Screenshot {
                    event: ScreenshotEvent::ClipboardReady {
                        request_id: 4_611_686_018_427_387_906,
                        path: "/Users/example/Library/Caches/uk.oklabs.ok-player/screenshots/.ok-player-clipboard-frame-1.png"
                            .to_owned(),
                        path_bytes: None,
                    },
                },
                Event::Screenshot {
                    event: ScreenshotEvent::Canceled {
                        request_id: 4_611_686_018_427_387_907,
                        message: "Screenshot canceled".to_owned(),
                    },
                },
                Event::Screenshot {
                    event: ScreenshotEvent::Failed {
                        request_id: 4_611_686_018_427_387_908,
                        message: "Couldn't save screenshot to /readonly: permission denied"
                            .to_owned(),
                    },
                },
                Event::Screenshot {
                    event: ScreenshotEvent::SettingsChanged {},
                },
            ],
        },
    );
}
