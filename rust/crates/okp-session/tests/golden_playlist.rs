//! The playlist documents' wire format, pinned by the hand-written
//! `fixtures/playlist-*.json` documents. Each Rust value must serialise to
//! exactly its fixture and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, DispatchReply, DispatchResult, Event, EventBatch, LibraryChange,
    MediaSource, PlaylistAction, PlaylistEntry, PlaylistState, Query, QueryEnvelope, QueryReply,
    QueryResult, QueueMode, RepeatMode, SnapshotChange, SourceKind, Status,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// The playlist's documents sit next to the others, so that a shell's own test
/// that every fixture is covered sees them too.
const PREFIX: &str = "playlist-";

/// The fixtures the tests below check, so that a new file cannot sit unchecked.
const CHECKED: &[&str] = &[
    "playlist-command-open.json",
    "playlist-command-next.json",
    "playlist-command-previous.json",
    "playlist-command-jump.json",
    "playlist-command-queue.json",
    "playlist-command-play-next.json",
    "playlist-command-move.json",
    "playlist-command-remove.json",
    "playlist-command-clear-queue.json",
    "playlist-command-library-changed.json",
    "playlist-command-set-repeat.json",
    "playlist-command-set-shuffle.json",
    "playlist-command-set-shuffle-unseeded.json",
    "playlist-command-set-auto-advance.json",
    "playlist-command-save-m3u.json",
    "playlist-reply-applied.json",
    "playlist-query.json",
    "playlist-query-reply.json",
    "playlist-query-reply-empty.json",
    "playlist-query-reply-waiting.json",
    "playlist-events.json",
    "playlist-enums.json",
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

fn playlist(action: PlaylistAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::Playlist { action },
    }
}

fn local(location: &str) -> MediaSource {
    MediaSource {
        kind: SourceKind::Local,
        location: location.to_owned(),
        path_bytes: None,
    }
}

fn entry(location: &str, title: &str) -> PlaylistEntry {
    PlaylistEntry {
        source: local(location),
        title: title.to_owned(),
    }
}

#[test]
fn every_playlist_command_matches_its_fixture() {
    golden(
        "playlist-command-open.json",
        playlist(PlaylistAction::Open {
            subtitles: Vec::new(),
            sources: vec![
                local("/Users/example/Movies/Show/Episode 1.mkv"),
                local("/Users/example/Movies/Extras"),
                local("/Users/example/Music/queue.m3u8"),
                MediaSource {
                    kind: SourceKind::Url,
                    location: "https://example.com/clip.mp4".to_owned(),
                    path_bytes: None,
                },
            ],
        }),
    );
    golden(
        "playlist-command-next.json",
        playlist(PlaylistAction::Next {}),
    );
    golden(
        "playlist-command-previous.json",
        playlist(PlaylistAction::Previous {}),
    );
    golden(
        "playlist-command-jump.json",
        playlist(PlaylistAction::Jump { index: 3 }),
    );
    golden(
        "playlist-command-queue.json",
        playlist(PlaylistAction::Queue {
            sources: vec![local("/Users/example/Movies/next.mkv")],
            mode: QueueMode::PlayNext,
        }),
    );
    golden(
        "playlist-command-play-next.json",
        playlist(PlaylistAction::PlayNext { index: 4 }),
    );
    golden(
        "playlist-command-move.json",
        playlist(PlaylistAction::Move { from: 2, to: 0 }),
    );
    golden(
        "playlist-command-remove.json",
        playlist(PlaylistAction::Remove { index: 1 }),
    );
    golden(
        "playlist-command-clear-queue.json",
        playlist(PlaylistAction::ClearQueue {}),
    );
    golden(
        "playlist-command-library-changed.json",
        playlist(PlaylistAction::LibraryChanged {
            change: LibraryChange::SignedOut,
        }),
    );
    golden(
        "playlist-command-set-repeat.json",
        playlist(PlaylistAction::SetRepeat {
            mode: RepeatMode::One,
        }),
    );
    golden(
        "playlist-command-set-shuffle.json",
        playlist(PlaylistAction::SetShuffle {
            enabled: true,
            seed: Some(42),
        }),
    );
    golden(
        "playlist-command-set-shuffle-unseeded.json",
        playlist(PlaylistAction::SetShuffle {
            enabled: false,
            seed: None,
        }),
    );
    golden(
        "playlist-command-set-auto-advance.json",
        playlist(PlaylistAction::SetAutoAdvance { enabled: false }),
    );
    golden(
        "playlist-command-save-m3u.json",
        playlist(PlaylistAction::SavePlaylist {
            path: "/Users/example/Music/queue.m3u".to_owned(),
        }),
    );
}

#[test]
fn the_applied_reply_matches_its_fixture() {
    golden(
        "playlist-reply-applied.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::Applied {},
        },
    );
}

#[test]
fn the_playlist_query_and_its_replies_match_their_fixtures() {
    golden(
        "playlist-query.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::Playlist {},
        },
    );
    golden(
        "playlist-query-reply.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Playlist {
                playlist: PlaylistState {
                    guest: false,
                    original_url: None,
                    items: vec![
                        entry("/Users/example/Movies/Show/Episode 1.mkv", "Episode 1.mkv"),
                        entry("/Users/example/Movies/Show/Episode 2.mkv", "Episode 2.mkv"),
                        PlaylistEntry {
                            source: MediaSource {
                                kind: SourceKind::Url,
                                location: "https://example.com/clip.mp4?token=a".to_owned(),
                                path_bytes: None,
                            },
                            title: "clip.mp4".to_owned(),
                        },
                    ],
                    current_index: Some(1),
                    next_index: Some(2),
                    previous_index: Some(0),
                    repeat: RepeatMode::All,
                    shuffle: true,
                    scanning: false,
                    waiting_at: None,
                    play_asked: false,
                },
            },
        },
    );
    golden(
        "playlist-query-reply-empty.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Playlist {
                playlist: PlaylistState {
                    guest: false,
                    original_url: None,
                    items: vec![],
                    current_index: None,
                    next_index: None,
                    previous_index: None,
                    repeat: RepeatMode::Off,
                    shuffle: false,
                    scanning: false,
                    waiting_at: None,
                    play_asked: false,
                },
            },
        },
    );
}

#[test]
fn a_playlist_whose_video_waits_for_play_matches_its_fixture() {
    golden(
        "playlist-query-reply-waiting.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Playlist {
                playlist: PlaylistState {
                    guest: false,
                    original_url: None,
                    items: vec![PlaylistEntry {
                        source: MediaSource {
                            kind: SourceKind::Url,
                            location: "https://www.youtube.com/watch?v=fixture0001".to_owned(),
                            path_bytes: None,
                        },
                        title: "Fixture YouTube".to_owned(),
                    }],
                    current_index: Some(0),
                    next_index: None,
                    previous_index: None,
                    repeat: RepeatMode::Off,
                    shuffle: false,
                    scanning: false,
                    waiting_at: Some(77),
                    play_asked: false,
                },
            },
        },
    );
}

#[test]
fn the_playlist_event_follows_the_snapshot_change_in_its_fixture() {
    golden(
        "playlist-events.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![
                Event::SnapshotChanged {
                    changes: vec![SnapshotChange::Status {
                        value: Status::Opening,
                    }],
                },
                Event::PlaylistChanged {
                    playlist: PlaylistState {
                        guest: false,
                        original_url: None,
                        items: vec![entry(
                            "/Users/example/Movies/Show/Episode 2.mkv",
                            "Episode 2.mkv",
                        )],
                        current_index: Some(0),
                        next_index: None,
                        previous_index: None,
                        repeat: RepeatMode::Off,
                        shuffle: false,
                        scanning: true,
                        waiting_at: None,
                        play_asked: false,
                    },
                },
            ],
        },
    );
}

#[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
struct Enums {
    repeat_mode: Vec<RepeatMode>,
    queue_mode: Vec<QueueMode>,
}

#[test]
fn every_playlist_enum_value_matches_the_enums_fixture() {
    // Exhaustive matches: a new value fails to compile until the fixture names it.
    let repeat_mode = vec![RepeatMode::Off, RepeatMode::One, RepeatMode::All];
    for value in &repeat_mode {
        match value {
            RepeatMode::Off | RepeatMode::One | RepeatMode::All => {}
        }
    }
    let queue_mode = vec![QueueMode::Append, QueueMode::PlayNext];
    for value in &queue_mode {
        match value {
            QueueMode::Append | QueueMode::PlayNext => {}
        }
    }
    golden(
        "playlist-enums.json",
        Enums {
            repeat_mode,
            queue_mode,
        },
    );
}

#[test]
fn every_playlist_fixture_file_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("the fixtures directory exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(PREFIX) && name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}

#[test]
fn playlist_documents_that_omit_optional_fields_or_carry_bad_indexes_are_judged() {
    let unseeded: CommandEnvelope = serde_json::from_str(
        r#"{"schema_version":1,"command":{"playlist":{"action":{"set_shuffle":{"enabled":true}}}}}"#,
    )
    .unwrap();
    assert_eq!(
        unseeded.command,
        Command::Playlist {
            action: PlaylistAction::SetShuffle {
                enabled: true,
                seed: None,
            },
        }
    );
    for bad in [
        r#"{"schema_version":1,"command":{"playlist":{"action":{"jump":{"index":-1}}}}}"#,
        r#"{"schema_version":1,"command":{"playlist":{"action":{"next":{"wrap":true}}}}}"#,
        r#"{"schema_version":1,"command":{"playlist":{"action":{"set_repeat":{"mode":"twice"}}}}}"#,
    ] {
        assert!(
            serde_json::from_str::<CommandEnvelope>(bad).is_err(),
            "{bad} must be refused"
        );
    }
}
