//! The wire format of the `youtube_access` command and event documents (#1117),
//! pinned by `fixtures/youtube_access/*.json`. Each Rust value must serialise to
//! exactly its fixture and decode back from it.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, Event, EventBatch, WebCookie, YoutubeAccessAction, YoutubeAccessEvent,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/youtube_access")
}

const CHECKED: &[&str] = &[
    "command-configure.json",
    "command-account.json",
    "command-account-cookies.json",
    "command-po-token.json",
    "command-po-token-unavailable.json",
    "command-cookies.json",
    "events-youtube-access.json",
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

fn command(action: YoutubeAccessAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::YoutubeAccess { action },
    }
}

fn cookie(name: &str, http_only: bool) -> WebCookie {
    WebCookie {
        name: name.to_owned(),
        value: "example-value".to_owned(),
        domain: ".youtube.com".to_owned(),
        path: "/".to_owned(),
        secure: true,
        http_only,
        expires: Some(1_900_000_000),
    }
}

#[test]
fn every_youtube_access_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixtures/youtube_access directory exists")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}

#[test]
fn youtube_access_commands_and_events_match_golden_fixtures() {
    golden(
        "command-configure.json",
        command(YoutubeAccessAction::Configure {
            web_view: true,
            managed_yt_dlp: true,
        }),
    );
    golden(
        "command-account.json",
        command(YoutubeAccessAction::Account { connected: true }),
    );
    golden(
        "command-account-cookies.json",
        command(YoutubeAccessAction::AccountCookies {
            generation: 31,
            cookies: vec![cookie("SAPISID", true)],
        }),
    );
    golden(
        "command-po-token.json",
        command(YoutubeAccessAction::PoToken {
            video_id: "yAOEZbQL2H0".to_owned(),
            visitor_data: Some("CgtWaXNpdG9y".to_owned()),
            content_token: "MnContentToken".to_owned(),
            session_token: Some("MnSessionToken".to_owned()),
            lifetime_seconds: 21_600,
        }),
    );
    golden(
        "command-po-token-unavailable.json",
        command(YoutubeAccessAction::PoTokenUnavailable {
            video_id: "yAOEZbQL2H0".to_owned(),
        }),
    );
    golden(
        "command-cookies.json",
        command(YoutubeAccessAction::Cookies {
            cookies: vec![cookie("SAPISID", true)],
        }),
    );
    golden(
        "events-youtube-access.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![
                Event::YoutubeAccess {
                    event: YoutubeAccessEvent::MintPoToken {
                        video_id: "yAOEZbQL2H0".to_owned(),
                    },
                },
                Event::YoutubeAccess {
                    event: YoutubeAccessEvent::ExportCookies {},
                },
                Event::YoutubeAccess {
                    event: YoutubeAccessEvent::CookiesRotated {
                        cookies: vec![cookie("__Secure-1PSIDTS", false)],
                    },
                },
                Event::YoutubeAccess {
                    event: YoutubeAccessEvent::AccountCookies { generation: 31 },
                },
            ],
        },
    );
}
