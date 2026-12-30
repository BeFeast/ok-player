//! Wire format tests for `subtitles` commands, replies, queries, and events,
//! pinned by `fixtures/subtitles/*.json`.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, DispatchReply, DispatchResult, Event, EventBatch, Query,
    QueryEnvelope, QueryReply, QueryResult, SecondaryTrackChoice, SubtitleAction,
    SubtitleActionResult, SubtitleCueContext, SubtitleCueMatchView, SubtitleCueStep,
    SubtitleLanguageChoice, SubtitleSearchCapabilityView, SubtitleSearchView,
    SubtitleServiceStatusView, SubtitleSettingsView, SubtitleStyleChoice, SubtitleValue,
    TrackChoice,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles")
}

const CHECKED: &[&str] = &[
    "command-replay-dialogue.json",
    "command-secondary-on-pause.json",
    "command-select-secondary.json",
    "command-update-settings.json",
    "command-step-cue.json",
    "command-seek-to-cue.json",
    "command-cycle-style.json",
    "query-subtitle-settings.json",
    "query-subtitle-search.json",
    "query-reply-subtitle-settings.json",
    "query-reply-subtitle-search.json",
    "reply-unavailable.json",
    "events-subtitles.json",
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

fn command(action: SubtitleAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::Subtitles { action },
    }
}

#[test]
fn every_subtitles_document_matches_its_fixture() {
    golden(
        "command-replay-dialogue.json",
        command(SubtitleAction::ReplayDialogue {}),
    );
    golden(
        "command-secondary-on-pause.json",
        command(SubtitleAction::SecondaryOnPause { enabled: true }),
    );
    golden(
        "command-select-secondary.json",
        command(SubtitleAction::SelectSecondary { id: Some(2) }),
    );
    golden(
        "command-update-settings.json",
        command(SubtitleAction::UpdateSettings {
            scale: Some(1.4),
            position: Some(90),
            style: Some("Classic".to_owned()),
            default_language: Some("ru,rus".to_owned()),
            clear_default_language: false,
            auto_load_external: Some(false),
        }),
    );
    golden(
        "command-step-cue.json",
        command(SubtitleAction::StepCue {
            direction: SubtitleCueStep::Next,
        }),
    );
    golden(
        "command-seek-to-cue.json",
        command(SubtitleAction::SeekToCue {
            start_seconds: 4.5,
            context: SubtitleCueContext {
                source_generation: 2,
                track_id: 1,
            },
        }),
    );
    golden(
        "command-cycle-style.json",
        command(SubtitleAction::CycleStyle {}),
    );

    golden(
        "query-subtitle-settings.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::SubtitleSettings {},
        },
    );
    golden(
        "query-subtitle-search.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::SubtitleSearch {
                query: "bravo".to_owned(),
                limit: Some(8),
            },
        },
    );

    golden(
        "query-reply-subtitle-settings.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::SubtitleSettings {
                settings: SubtitleSettingsView {
                    scale: 1.0,
                    position: 100,
                    style: "Default".to_owned(),
                    style_label: "Default".to_owned(),
                    default_language: None,
                    auto_load_external: true,
                    language_options: vec![
                        SubtitleLanguageChoice {
                            value: None,
                            label: "Last chosen language".to_owned(),
                        },
                        SubtitleLanguageChoice {
                            value: Some("en,eng".to_owned()),
                            label: "English".to_owned(),
                        },
                    ],
                    style_options: vec![
                        SubtitleStyleChoice {
                            key: "Default".to_owned(),
                            label: "Default".to_owned(),
                        },
                        SubtitleStyleChoice {
                            key: "Bold".to_owned(),
                            label: "Bold".to_owned(),
                        },
                        SubtitleStyleChoice {
                            key: "Classic".to_owned(),
                            label: "Classic".to_owned(),
                        },
                        SubtitleStyleChoice {
                            key: "Contrast".to_owned(),
                            label: "High contrast".to_owned(),
                        },
                    ],
                    has_media: true,
                    primary_label: "en · SRT · External".to_owned(),
                    secondary_label: "rus · SRT".to_owned(),
                    primary_tracks: vec![
                        TrackChoice {
                            id: None,
                            label: "Off".to_owned(),
                            selected: false,
                            audio_detail: None,
                        },
                        TrackChoice {
                            id: Some(1),
                            label: "en · SRT · External".to_owned(),
                            selected: true,
                            audio_detail: None,
                        },
                        TrackChoice {
                            id: Some(2),
                            label: "rus · SRT".to_owned(),
                            selected: false,
                            audio_detail: None,
                        },
                    ],
                    can_offer_secondary: true,
                    secondary_on_pause: false,
                    secondary_tracks: vec![
                        SecondaryTrackChoice {
                            id: None,
                            label: "Off".to_owned(),
                            selected: false,
                            is_primary: false,
                        },
                        SecondaryTrackChoice {
                            id: Some(1),
                            label: "en · SRT · External".to_owned(),
                            selected: false,
                            is_primary: true,
                        },
                        SecondaryTrackChoice {
                            id: Some(2),
                            label: "rus · SRT".to_owned(),
                            selected: true,
                            is_primary: false,
                        },
                    ],
                    delay: SubtitleValue {
                        value: 0.25,
                        label: "+250 ms".to_owned(),
                        reported: Some(0.25),
                    },
                    live_scale: SubtitleValue {
                        value: 1.0,
                        label: "100%".to_owned(),
                        reported: Some(1.0),
                    },
                    preset_applies: true,
                    preset_hint: "The current SRT track uses the selected OK Player preset."
                        .to_owned(),
                    preset_status: None,
                    can_step_cue: true,
                    search: SubtitleSearchCapabilityView {
                        available: true,
                        reason: "available".to_owned(),
                        message: "Search the selected external SRT, ASS or LRC subtitle track".to_owned(),
                    },
                    scribe: SubtitleServiceStatusView {
                        label: "Generate subtitles…".to_owned(),
                        badge: "SOON".to_owned(),
                        message:
                            "Scribe subtitle generation is coming later. No network request will be made."
                                .to_owned(),
                        available: false,
                    },
                    online_search: SubtitleServiceStatusView {
                        label: "Search subtitles online…".to_owned(),
                        badge: "SOON".to_owned(),
                        message:
                            "Online subtitle search is coming later. No network request will be made."
                                .to_owned(),
                        available: false,
                    },
                },
            },
        },
    );

    golden(
        "query-reply-subtitle-search.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::SubtitleSearch {
                search: SubtitleSearchView {
                    available: true,
                    status: "1 matching cue".to_owned(),
                    matches: vec![SubtitleCueMatchView {
                        cue_index: 1,
                        context: SubtitleCueContext {
                            source_generation: 2,
                            track_id: 1,
                        },
                        start_seconds: 4.5,
                        timestamp_label: "0:04".to_owned(),
                        text: "Bravo target cue".to_owned(),
                    }],
                },
            },
        },
    );

    golden(
        "reply-unavailable.json",
        DispatchReply {
            schema_version: SCHEMA_VERSION,
            result: DispatchResult::Subtitles {
                result: SubtitleActionResult::Unavailable {
                    message:
                        "Scribe subtitle generation is coming later. No network request will be made."
                            .to_owned(),
                },
            },
        },
    );

    golden(
        "events-subtitles.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![Event::SubtitlesChanged {}],
        },
    );

    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .unwrap()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().into_owned();
            name.ends_with(".json").then_some(name)
        })
        .collect();
    let expected: BTreeSet<String> = CHECKED.iter().map(|&name| name.to_owned()).collect();
    assert_eq!(on_disk, expected);
}
