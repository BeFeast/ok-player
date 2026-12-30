//! Golden wire-format tests for `fixtures/replay_cache/`.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_core::replay_cache::replay_cache_limit_options;
use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, Event, EventBatch, Query, QueryEnvelope, QueryReply, QueryResult,
    ReplayCacheAction, ReplayCacheSourceState, ReplayCacheStatusKind, ReplayCacheView,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/replay_cache")
}

const CHECKED: &[&str] = &[
    "command-set-enabled.json",
    "command-set-limit.json",
    "command-cancel-download.json",
    "command-clear.json",
    "query-replay-cache.json",
    "query-reply-replay-cache.json",
    "event-replay-cache-changed.json",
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
fn replay_cache_commands_queries_and_events_match_their_fixtures() {
    golden(
        "command-set-enabled.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::ReplayCache {
                action: ReplayCacheAction::SetEnabled { enabled: false },
            },
        },
    );
    golden(
        "command-set-limit.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::ReplayCache {
                action: ReplayCacheAction::SetLimit {
                    max_bytes: 1_073_741_824,
                },
            },
        },
    );
    golden(
        "command-cancel-download.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::ReplayCache {
                action: ReplayCacheAction::CancelDownload {},
            },
        },
    );
    golden(
        "command-clear.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::ReplayCache {
                action: ReplayCacheAction::Clear {},
            },
        },
    );
    golden(
        "query-replay-cache.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::ReplayCache {},
        },
    );
    golden(
        "query-reply-replay-cache.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::ReplayCache {
                replay_cache: ReplayCacheView {
                    enabled: true,
                    private_session: false,
                    status: ReplayCacheStatusKind::Ready,
                    status_label: "Replay ready for History".to_owned(),
                    downloading: false,
                    download_percent: None,
                    can_cancel: false,
                    can_clear: true,
                    entry_count: 2,
                    pinned_count: 1,
                    used_bytes: 1_048_576,
                    staged_bytes: 0,
                    capacity_bytes: 5_368_709_120,
                    usage_label: "1 MiB of 5 GiB · 2 items, 1 active".to_owned(),
                    limit_options: replay_cache_limit_options(),
                    active_source_state: ReplayCacheSourceState::PlayingCached,
                    active_source_label: "Playing from replay cache".to_owned(),
                    last_notice: Some("Replay ready for History".to_owned()),
                    shared_copy_state: None,
                },
            },
        },
    );
    golden(
        "event-replay-cache-changed.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![Event::ReplayCacheChanged {}],
        },
    );
}

#[test]
fn every_replay_cache_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("the replay_cache fixtures directory exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
