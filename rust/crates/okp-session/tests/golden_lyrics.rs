//! Golden protocol fixtures for local sidecar and LRCLIB lyrics commands, queries, and events.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, Event, EventBatch, LyricsAction, LyricsLineView, LyricsLookupState,
    LyricsLookupView, LyricsSourceKind, LyricsState, LyricsView, MediaSource, Query, QueryEnvelope,
    QueryReply, QueryResult, SourceKind,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const CHECKED: &[&str] = &[
    "command-cancel.json",
    "command-configure.json",
    "command-lookup.json",
    "command-practice.json",
    "command-loop-phrase.json",
    "command-end-phrase.json",
    "enums.json",
    "events.json",
    "lookup-enums.json",
    "query-lyrics-at.json",
    "query-lyrics-lookup-at.json",
    "query-lyrics-lookup.json",
    "query-lyrics-stage-at.json",
    "query-lyrics-stage.json",
    "query-lyrics.json",
    "query-reply-invalid.json",
    "query-reply-lookup-error.json",
    "query-reply-lookup-instrumental.json",
    "query-reply-lookup-loading.json",
    "query-reply-lookup-not-found.json",
    "query-reply-stage.json",
    "query-reply-lookup-synced.json",
    "query-reply-missing.json",
    "query-reply-plain.json",
    "query-reply-synced.json",
];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("lyrics")
}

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
        serde_json::to_value(&expected).expect("lyrics protocol serialises"),
        document,
        "{name}: Rust value no longer serialises to the fixture"
    );
    let decoded: T = serde_json::from_value(document)
        .unwrap_or_else(|error| panic!("{name} no longer decodes: {error}"));
    assert_eq!(decoded, expected, "{name}: decoding changed the value");
}

fn local(location: &str) -> MediaSource {
    MediaSource {
        kind: SourceKind::Local,
        location: location.to_owned(),
        path_bytes: None,
    }
}

#[test]
fn lyrics_queries_replies_and_events_match_fixtures() {
    golden(
        "command-lookup.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::Lookup {},
            },
        },
    );
    golden(
        "command-cancel.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::Cancel {},
            },
        },
    );
    golden(
        "command-practice.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::Practice {
                    generation: 7,
                    role: okp_core::lrc::practice::Role::A,
                    hints: okp_core::lrc::practice::Hints::Fade,
                },
            },
        },
    );
    golden(
        "command-loop-phrase.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::LoopPhrase {
                    generation: 7,
                    first_line: 1,
                    line_count: 2,
                    guide: true,
                },
            },
        },
    );
    golden(
        "command-end-phrase.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::EndPhrase { generation: 7 },
            },
        },
    );
    golden(
        "command-configure.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::Lyrics {
                action: LyricsAction::Configure {
                    base_url: Some("http://127.0.0.1:41234".to_owned()),
                    timeout_ms: Some(1500),
                },
            },
        },
    );
    golden(
        "query-lyrics.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::Lyrics { at: None },
        },
    );
    golden(
        "query-lyrics-at.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::Lyrics { at: Some(17.5) },
        },
    );
    golden(
        "query-lyrics-lookup.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::LyricsLookup { at: None },
        },
    );
    golden(
        "query-lyrics-lookup-at.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::LyricsLookup { at: Some(13.5) },
        },
    );
    golden(
        "query-lyrics-stage.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::LyricsStage { at: None },
        },
    );
    golden(
        "query-lyrics-stage-at.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::LyricsStage { at: Some(13.5) },
        },
    );
    golden(
        "query-reply-synced.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Lyrics {
                lyrics: LyricsView {
                    source: Some(local("/Users/example/Music/Neon Skyline.mp3")),
                    generation: 2,
                    header: "LYRICS".to_owned(),
                    state: LyricsState::Synced,
                    message: None,
                    lines: vec![
                        LyricsLineView {
                            time_seconds: 0.0,
                            text: "City lights blur into the rain".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                        LyricsLineView {
                            time_seconds: 5.4,
                            text: "♪".to_owned(),
                            is_gap: true,
                            words: Vec::new(),
                        },
                        LyricsLineView {
                            time_seconds: 16.8,
                            text: "A neon skyline out of sight".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                    ],
                    active_index: Some(2),
                },
            },
        },
    );
    golden(
        "query-reply-plain.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Lyrics {
                lyrics: LyricsView {
                    source: Some(local("/Users/example/Music/Plain Song.flac")),
                    generation: 3,
                    header: "LYRICS · NOT SYNCED".to_owned(),
                    state: LyricsState::Plain,
                    message: None,
                    lines: vec![
                        LyricsLineView {
                            time_seconds: 0.0,
                            text: "Wander down the boulevard".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                        LyricsLineView {
                            time_seconds: 0.0,
                            text: "Counting every falling star".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                    ],
                    active_index: None,
                },
            },
        },
    );
    golden(
        "query-reply-missing.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Lyrics {
                lyrics: LyricsView {
                    source: Some(local("/Users/example/Music/Instrumental.mp3")),
                    generation: 4,
                    header: "LYRICS".to_owned(),
                    state: LyricsState::Missing,
                    message: Some("No lyrics found for this track".to_owned()),
                    lines: vec![],
                    active_index: None,
                },
            },
        },
    );
    golden(
        "query-reply-invalid.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Lyrics {
                lyrics: LyricsView {
                    source: Some(local("/Users/example/Music/Corrupt.mp3")),
                    generation: 5,
                    header: "LYRICS".to_owned(),
                    state: LyricsState::Invalid,
                    message: Some("Local lyrics file could not be read".to_owned()),
                    lines: vec![],
                    active_index: None,
                },
            },
        },
    );
    golden(
        "query-reply-lookup-loading.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsLookup {
                lyrics: LyricsLookupView {
                    source: Some(local("/Users/example/Music/Slow Signal.mp3")),
                    generation: 6,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::Loading,
                    origin: LyricsSourceKind::None,
                    message: Some("Searching LRCLIB for lyrics…".to_owned()),
                    detail: Some("Matching track metadata against LRCLIB.".to_owned()),
                    lines: vec![],
                    active_index: None,
                    stage: Vec::new(),
                    practice: None,
                    lookup_in_flight: true,
                    can_lookup_online: false,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "query-reply-lookup-synced.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsLookup {
                lyrics: LyricsLookupView {
                    source: Some(local("/Users/example/Music/Midnight Echo.mp3")),
                    generation: 7,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::Synced,
                    origin: LyricsSourceKind::LrclibExact,
                    message: None,
                    detail: None,
                    lines: vec![
                        LyricsLineView {
                            time_seconds: 0.5,
                            text: "Echoes across the midnight sky".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                        LyricsLineView {
                            time_seconds: 4.0,
                            text: "♪".to_owned(),
                            is_gap: true,
                            words: Vec::new(),
                        },
                    ],
                    active_index: Some(0),
                    stage: Vec::new(),
                    practice: None,
                    lookup_in_flight: false,
                    can_lookup_online: false,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "query-reply-stage.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsStage {
                lyrics: LyricsLookupView {
                    source: Some(local("/media/Midnight Echo.mp3")),
                    generation: 7,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::Synced,
                    origin: LyricsSourceKind::Sidecar,
                    message: None,
                    detail: None,
                    lines: vec![
                        LyricsLineView {
                            time_seconds: 1.0,
                            text: "🎤שלום go go".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                        LyricsLineView {
                            time_seconds: 3.0,
                            text: "Again".to_owned(),
                            is_gap: false,
                            words: Vec::new(),
                        },
                    ],
                    active_index: Some(0),
                    stage: okp_core::lrc::stage_cues(
                        &okp_core::lrc::parse(Some(
                            "[00:01]<00:01>🎤שלום <00:01.04>go <00:01.08>go <00:01.12>\n[00:03]Again",
                        )),
                        1.0,
                    ),
                    practice: None,
                    lookup_in_flight: false,
                    can_lookup_online: false,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "query-reply-lookup-instrumental.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsLookup {
                lyrics: LyricsLookupView {
                    source: Some(local("/Users/example/Music/Glass Horizon.mp3")),
                    generation: 8,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::Instrumental,
                    origin: LyricsSourceKind::LrclibExact,
                    message: Some("Instrumental track".to_owned()),
                    detail: Some("LRCLIB marks this track as instrumental.".to_owned()),
                    lines: vec![],
                    active_index: None,
                    stage: Vec::new(),
                    practice: None,
                    lookup_in_flight: false,
                    can_lookup_online: false,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "query-reply-lookup-not-found.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsLookup {
                lyrics: LyricsLookupView {
                    source: Some(local("/Users/example/Music/Lost Transmission.mp3")),
                    generation: 9,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::NotFound,
                    origin: LyricsSourceKind::None,
                    message: Some("No lyrics found on LRCLIB".to_owned()),
                    detail: Some(
                        "No matching lyrics were returned for this track's metadata.".to_owned(),
                    ),
                    lines: vec![],
                    active_index: None,
                    stage: Vec::new(),
                    practice: None,
                    lookup_in_flight: false,
                    can_lookup_online: true,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "query-reply-lookup-error.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LyricsLookup {
                lyrics: LyricsLookupView {
                    source: Some(local("/Users/example/Music/Stalled Relay.mp3")),
                    generation: 10,
                    header: "LYRICS".to_owned(),
                    state: LyricsLookupState::Error,
                    origin: LyricsSourceKind::None,
                    message: Some("Lyrics lookup timed out".to_owned()),
                    detail: Some("LRCLIB did not respond in time. Try again.".to_owned()),
                    lines: vec![],
                    active_index: None,
                    stage: Vec::new(),
                    practice: None,
                    lookup_in_flight: false,
                    can_lookup_online: true,
                    private_session: false,
                },
            },
        },
    );
    golden(
        "events.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![Event::LyricsChanged {}],
        },
    );
}

#[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
struct Enums {
    lyrics_state: Vec<LyricsState>,
}

#[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
struct LookupEnums {
    lyrics_lookup_state: Vec<LyricsLookupState>,
    lyrics_source_kind: Vec<LyricsSourceKind>,
}

#[test]
fn every_lyrics_enum_value_matches_the_fixture() {
    let states = vec![
        LyricsState::Unavailable,
        LyricsState::Loading,
        LyricsState::Synced,
        LyricsState::Plain,
        LyricsState::Missing,
        LyricsState::Invalid,
    ];
    for state in &states {
        match state {
            LyricsState::Unavailable
            | LyricsState::Loading
            | LyricsState::Synced
            | LyricsState::Plain
            | LyricsState::Missing
            | LyricsState::Invalid => {}
        }
    }
    golden(
        "enums.json",
        Enums {
            lyrics_state: states,
        },
    );

    let lookup_states = vec![
        LyricsLookupState::Unavailable,
        LyricsLookupState::Loading,
        LyricsLookupState::Synced,
        LyricsLookupState::Plain,
        LyricsLookupState::Instrumental,
        LyricsLookupState::Missing,
        LyricsLookupState::Invalid,
        LyricsLookupState::NotFound,
        LyricsLookupState::Error,
    ];
    for state in &lookup_states {
        match state {
            LyricsLookupState::Unavailable
            | LyricsLookupState::Loading
            | LyricsLookupState::Synced
            | LyricsLookupState::Plain
            | LyricsLookupState::Instrumental
            | LyricsLookupState::Missing
            | LyricsLookupState::Invalid
            | LyricsLookupState::NotFound
            | LyricsLookupState::Error => {}
        }
    }
    let sources = vec![
        LyricsSourceKind::None,
        LyricsSourceKind::Sidecar,
        LyricsSourceKind::Cache,
        LyricsSourceKind::LrclibExact,
        LyricsSourceKind::LrclibSearch,
        LyricsSourceKind::Karaoke,
    ];
    for source in &sources {
        match source {
            LyricsSourceKind::None
            | LyricsSourceKind::Sidecar
            | LyricsSourceKind::Cache
            | LyricsSourceKind::LrclibExact
            | LyricsSourceKind::LrclibSearch
            | LyricsSourceKind::Karaoke => {}
        }
    }
    golden(
        "lookup-enums.json",
        LookupEnums {
            lyrics_lookup_state: lookup_states,
            lyrics_source_kind: sources,
        },
    );
}

#[test]
fn every_lyrics_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("lyrics fixtures dir exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
