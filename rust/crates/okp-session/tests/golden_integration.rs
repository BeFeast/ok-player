//! Golden wire-format tests for `fixtures/integration/`.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_core::integration::evaluate_integration_status;
use okp_core::ok_player_uri::{PlaybackSummary, Target};
use okp_session::SCHEMA_VERSION;
use okp_session::integration::{LinkOrigin, inspect_link};
use okp_session::protocol::{
    BrowserBridgeProbe, Command, CommandEnvelope, CompanionHandoffProbe, FileAssociationProbe,
    FileRevealProbe, IntegrationProbe, MediaControlsProbe, Query, QueryEnvelope, QueryReply,
    QueryResult, UriSchemeProbe,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/integration")
}

const CHECKED: &[&str] = &[
    "command-restore-queue.json",
    "command-play-on.json",
    "command-discard-queue-resume.json",
    "command-close-for-quit.json",
    "command-close-for-quit-incomplete.json",
    "command-handle-link.json",
    "command-handle-launch-args.json",
    "command-set-uri-scheme-handling.json",
    "query-inspect-link.json",
    "query-reply-inspect-link.json",
    "query-integration-status.json",
    "query-reply-integration-status.json",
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

fn sample_probe() -> IntegrationProbe {
    IntegrationProbe {
        uri_scheme: UriSchemeProbe {
            bundle_registered: true,
            handling_enabled: true,
            default_handler_matches: Some(true),
        },
        file_associations: FileAssociationProbe {
            declared_video_types: 20,
            declared_audio_types: 12,
            declared_playlist_types: 2,
            declared_folder_type: true,
            default_key_types: Some(0),
            checked_key_types: 5,
        },
        media_controls: MediaControlsProbe {
            now_playing_active: true,
            remote_commands_registered: true,
            dock_menu_available: true,
            display_sleep_available: true,
            host_privilege_note: None,
        },
        file_reveal: FileRevealProbe {
            supported: true,
            active_source_revealable: true,
        },
        browser_bridge: BrowserBridgeProbe::default(),
        companion_handoff: CompanionHandoffProbe {
            cli_handoff_supported: true,
            history_index_available: true,
            private_session: false,
            last_handoff_summary: Some("open (Launch Services): open".to_owned()),
        },
    }
}

#[test]
fn integration_commands_and_queries_match_their_fixtures() {
    for (name, command) in [
        ("command-restore-queue.json", Command::RestoreQueue {}),
        (
            "command-play-on.json",
            Command::PlayOn {
                pressed: "1800000000".to_owned(),
            },
        ),
        (
            "command-discard-queue-resume.json",
            Command::DiscardQueueResume {},
        ),
        (
            "command-close-for-quit.json",
            Command::CloseForQuit {
                queue_incomplete: false,
            },
        ),
        (
            "command-close-for-quit-incomplete.json",
            Command::CloseForQuit {
                queue_incomplete: true,
            },
        ),
    ] {
        golden(
            name,
            CommandEnvelope {
                schema_version: SCHEMA_VERSION,
                command,
            },
        );
    }
    golden(
        "command-handle-link.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::HandleLink {
                uri: "ok-player://open?url=https%3A%2F%2Fexample.com%2Fclip.mp4&t=90".to_owned(),
                origin: LinkOrigin::LaunchServices,
            },
        },
    );
    golden(
        "command-handle-launch-args.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::HandleLaunchArgs {
                args: vec![
                    "/Users/example/Movies/film.mkv".to_owned(),
                    "--resume".to_owned(),
                    "90".to_owned(),
                    "--sub".to_owned(),
                    "off".to_owned(),
                    "--audio".to_owned(),
                    "2".to_owned(),
                ],
                origin: LinkOrigin::CommandLine,
            },
        },
    );
    golden(
        "command-set-uri-scheme-handling.json",
        CommandEnvelope {
            schema_version: SCHEMA_VERSION,
            command: Command::SetUriSchemeHandling { enabled: false },
        },
    );
    golden(
        "query-inspect-link.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::InspectLink {
                uri: "ok-player://add?url=https%3A%2F%2Fexample.com%2Fclip.mp4".to_owned(),
            },
        },
    );
    let playing =
        PlaybackSummary::playing(Target::Url("https://example.com/current.mp4".to_owned()));
    golden(
        "query-reply-inspect-link.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::LinkInspection {
                inspection: inspect_link(
                    "ok-player://add?url=https%3A%2F%2Fexample.com%2Fclip.mp4",
                    &playing,
                ),
            },
        },
    );
    let probe = sample_probe();
    golden(
        "query-integration-status.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::IntegrationStatus {
                probe: probe.clone(),
            },
        },
    );
    golden(
        "query-reply-integration-status.json",
        QueryReply {
            schema_version: SCHEMA_VERSION,
            result: QueryResult::IntegrationStatus {
                status: evaluate_integration_status(&probe),
            },
        },
    );
}

#[test]
fn every_integration_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("the integration fixtures directory exists")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}
