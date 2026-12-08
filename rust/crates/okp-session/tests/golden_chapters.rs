//! The wire format of the `chapters` command, reply, and query documents, pinned by
//! `fixtures/chapters/*.json`. Each Rust value must serialise to exactly its fixture
//! and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    BookmarkRow, ChapterRow, ChaptersAction, ChaptersActionResult, ChaptersView, Command,
    CommandEnvelope, DispatchReply, DispatchResult, IntervalMarkerRow, Query, QueryEnvelope,
    QueryReply, QueryResult,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/chapters")
}

const CHECKED: &[&str] = &[
    "command-select.json",
    "command-previous.json",
    "command-next.json",
    "command-add-bookmark.json",
    "command-rename-bookmark.json",
    "command-remove-bookmark.json",
    "command-jump-bookmark.json",
    "reply-done.json",
    "reply-unchanged.json",
    "reply-suppressed.json",
    "reply-failed.json",
    "query-chapters.json",
    "query-reply-chapters.json",
    "query-reply-chapters-markers.json",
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

fn command(action: ChaptersAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::Chapters { action },
    }
}

fn reply(result: ChaptersActionResult) -> DispatchReply {
    DispatchReply {
        schema_version: SCHEMA_VERSION,
        result: DispatchResult::Chapters { result },
    }
}

#[test]
fn every_chapters_command_and_reply_matches_its_fixture() {
    golden(
        "command-select.json",
        command(ChaptersAction::Select { index: 2 }),
    );
    golden(
        "command-previous.json",
        command(ChaptersAction::Previous {}),
    );
    golden("command-next.json", command(ChaptersAction::Next {}));
    golden(
        "command-add-bookmark.json",
        command(ChaptersAction::AddBookmark {
            time: Some(42.5),
            title: Some("Key scene".to_owned()),
        }),
    );
    golden(
        "command-rename-bookmark.json",
        command(ChaptersAction::RenameBookmark {
            time: 42.5,
            title: "Climax".to_owned(),
        }),
    );
    golden(
        "command-remove-bookmark.json",
        command(ChaptersAction::RemoveBookmark { time: 42.5 }),
    );
    golden(
        "command-jump-bookmark.json",
        command(ChaptersAction::JumpBookmark { time: 42.5 }),
    );

    golden(
        "reply-done.json",
        reply(ChaptersActionResult::Done {
            message: "Bookmarked 00:42".to_owned(),
        }),
    );
    golden(
        "reply-unchanged.json",
        reply(ChaptersActionResult::Unchanged {
            message: "Bookmark already here".to_owned(),
        }),
    );
    golden(
        "reply-suppressed.json",
        reply(ChaptersActionResult::Suppressed {
            message: "Private session — bookmark not saved".to_owned(),
        }),
    );
    golden(
        "reply-failed.json",
        reply(ChaptersActionResult::Failed {
            message: "Couldn’t save bookmark: Permission denied".to_owned(),
        }),
    );
}

#[test]
fn chapters_query_and_reply_match_fixtures() {
    golden(
        "query-chapters.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::Chapters {},
        },
    );
    golden(
        "query-reply-chapters.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Chapters {
                view: ChaptersView {
                    chapters: vec![
                        ChapterRow {
                            index: 0,
                            time: 0.0,
                            title: "Cold Open".to_owned(),
                            time_label: "00:00".to_owned(),
                            is_current: false,
                        },
                        ChapterRow {
                            index: 1,
                            time: 60.0,
                            title: "Main Titles".to_owned(),
                            time_label: "01:00".to_owned(),
                            is_current: true,
                        },
                    ],
                    current_index: Some(1),
                    can_previous: true,
                    can_next: false,
                    chapters_heading: Some("CHAPTERS · 2".to_owned()),
                    empty_message: None,
                    markers: Vec::new(),
                    markers_heading: None,
                    markers_caption: None,
                    marker_ticks: Vec::new(),
                    bookmarks: vec![BookmarkRow {
                        time: 42.5,
                        custom_title: Some("Key scene".to_owned()),
                        title: "Key scene".to_owned(),
                        time_label: "00:42".to_owned(),
                    }],
                    bookmarks_heading: Some("BOOKMARKS · 1".to_owned()),
                    bookmark_ticks: vec![42.5 / 120.0],
                    bookmarks_supported: true,
                    can_add_bookmark: true,
                    private_session: false,
                    privacy_notice: None,
                },
            },
        },
    );
}

#[test]
fn interval_markers_view_matches_its_fixture() {
    let markers = [0.0, 30.0, 60.0, 90.0]
        .into_iter()
        .enumerate()
        .map(|(index, time)| IntervalMarkerRow {
            index,
            time,
            title: format!("Marker {}", index + 1),
            time_label: format!("{:02}:{:02}", time as u64 / 60, time as u64 % 60),
        })
        .collect();
    golden(
        "query-reply-chapters-markers.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::Chapters {
                view: ChaptersView {
                    chapters: Vec::new(),
                    current_index: None,
                    can_previous: false,
                    can_next: false,
                    chapters_heading: None,
                    empty_message: None,
                    markers,
                    markers_heading: Some("INTERVAL MARKERS · 4".to_owned()),
                    markers_caption: Some(
                        "Evenly spaced preview points for media without chapter metadata."
                            .to_owned(),
                    ),
                    marker_ticks: vec![30.0 / 95.0, 60.0 / 95.0, 90.0 / 95.0],
                    bookmarks: Vec::new(),
                    bookmarks_heading: Some("BOOKMARKS · 0".to_owned()),
                    bookmark_ticks: Vec::new(),
                    bookmarks_supported: true,
                    can_add_bookmark: true,
                    private_session: false,
                    privacy_notice: None,
                },
            },
        },
    );
}

#[test]
fn every_chapters_fixture_is_covered() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/chapters exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
