//! Golden protocol fixtures for on-demand karaoke commands, queries, and events.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;
use std::path::PathBuf;

use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{
    Command, CommandEnvelope, Event, EventBatch, KaraokeAction, KaraokeAuthMode,
    KaraokeConnectionState, KaraokeMode, KaraokeServiceView, KaraokeState, KaraokeTokenEdit,
    KaraokeView, MediaSource, Query, QueryEnvelope, QueryReply, QueryResult, SourceKind,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CHECKED: &[&str] = &[
    "command-cancel.json",
    "command-configure.json",
    "command-set-mode.json",
    "command-start.json",
    "command-open.json",
    "enums.json",
    "events.json",
    "query-karaoke.json",
    "query-reply-failed.json",
    "query-reply-processing.json",
    "query-reply-ready.json",
    "command-save-service.json",
    "command-save-service-keep.json",
    "command-test-connection.json",
    "query-karaoke-service.json",
    "query-reply-service-connected.json",
    "query-reply-service-not-set-up.json",
    "service-enums.json",
    "command-set-vocal-level.json",
    "query-reply-blend.json",
    "query-reply-no-vocals.json",
];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("karaoke")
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
        serde_json::to_value(&expected).expect("karaoke protocol serialises"),
        document,
        "{name}: Rust value no longer serialises to the fixture"
    );
    let decoded: T = serde_json::from_value(document)
        .unwrap_or_else(|error| panic!("{name} no longer decodes: {error}"));
    assert_eq!(decoded, expected, "{name}: decoding changed the value");
}

fn command(action: KaraokeAction) -> CommandEnvelope {
    CommandEnvelope {
        schema_version: SCHEMA_VERSION,
        command: Command::Karaoke { action },
    }
}

fn view(state: KaraokeState) -> KaraokeView {
    KaraokeView {
        source: Some(MediaSource {
            kind: SourceKind::Local,
            location: "/Users/example/Music/Neon Skyline.mp3".to_owned(),
            path_bytes: None,
        }),
        state,
        mode: KaraokeMode::Original,
        message: None,
        detail: None,
        progress: None,
        can_start: false,
        can_cancel: false,
        has_lyrics: false,
        has_vocals: false,
        configured: true,
        private_session: false,
        vocal_level: 0,
        can_blend: false,
        blend_note: None,
        audio_graph: None,
    }
}

fn reply(karaoke: KaraokeView) -> QueryReply {
    QueryReply {
        schema_version: SCHEMA_VERSION,
        result: QueryResult::Karaoke { karaoke },
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Enums {
    karaoke_state: Vec<KaraokeState>,
    karaoke_mode: Vec<KaraokeMode>,
}

#[test]
fn every_fixture_is_checked() {
    let on_disk: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("karaoke fixtures")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let checked: BTreeSet<String> = CHECKED.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(on_disk, checked);
}

#[test]
fn karaoke_protocol_matches_the_golden_documents() {
    golden("command-start.json", command(KaraokeAction::Start {}));
    golden("command-cancel.json", command(KaraokeAction::Cancel {}));
    golden(
        "command-open.json",
        command(KaraokeAction::Open {
            source: MediaSource {
                kind: SourceKind::Local,
                location: "/Users/example/Music/Karaoke Fixture.mp3".to_owned(),
                path_bytes: None,
            },
            resume_from: Some(42.0),
        }),
    );
    golden(
        "command-set-mode.json",
        command(KaraokeAction::SetMode {
            mode: KaraokeMode::Original,
        }),
    );
    golden(
        "command-configure.json",
        command(KaraokeAction::Configure {
            service_url: Some("http://127.0.0.1:41235".to_owned()),
            token: Some("verify-token".to_owned()),
        }),
    );
    golden(
        "query-karaoke.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::Karaoke {},
        },
    );
    golden(
        "query-reply-processing.json",
        reply(KaraokeView {
            message: Some("Separating vocals and instruments".to_owned()),
            detail: Some("Separating stems".to_owned()),
            progress: Some(0.4),
            can_cancel: true,
            ..view(KaraokeState::Processing)
        }),
    );
    golden(
        "query-reply-ready.json",
        reply(KaraokeView {
            mode: KaraokeMode::Instrumental,
            message: Some("Karaoke ready".to_owned()),
            has_lyrics: true,
            ..view(KaraokeState::Ready)
        }),
    );
    golden(
        "command-set-vocal-level.json",
        command(KaraokeAction::SetVocalLevel { level: 50 }),
    );
    golden(
        "query-reply-blend.json",
        reply(KaraokeView {
            mode: KaraokeMode::Instrumental,
            message: Some("Karaoke ready".to_owned()),
            has_lyrics: true,
            has_vocals: true,
            vocal_level: 50,
            can_blend: true,
            audio_graph: Some(
                "[aid3]volume=0.50[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]"
                    .to_owned(),
            ),
            ..view(KaraokeState::Ready)
        }),
    );
    golden(
        "query-reply-no-vocals.json",
        reply(KaraokeView {
            mode: KaraokeMode::Instrumental,
            message: Some("Karaoke ready".to_owned()),
            has_lyrics: true,
            vocal_level: 50,
            blend_note: Some("No vocals stem for this track · vocal blend is off".to_owned()),
            ..view(KaraokeState::Ready)
        }),
    );
    golden(
        "query-reply-failed.json",
        reply(KaraokeView {
            message: Some("Karaoke service is unreachable".to_owned()),
            detail: Some("connection refused".to_owned()),
            can_start: true,
            ..view(KaraokeState::Failed)
        }),
    );
    golden(
        "events.json",
        EventBatch {
            schema_version: SCHEMA_VERSION,
            events: vec![Event::KaraokeChanged {}],
        },
    );

    let states = vec![
        KaraokeState::Unavailable,
        KaraokeState::Idle,
        KaraokeState::Checking,
        KaraokeState::Uploading,
        KaraokeState::Processing,
        KaraokeState::Downloading,
        KaraokeState::Ready,
        KaraokeState::Failed,
        KaraokeState::Cancelled,
    ];
    for state in &states {
        match state {
            KaraokeState::Unavailable
            | KaraokeState::Idle
            | KaraokeState::Checking
            | KaraokeState::Uploading
            | KaraokeState::Processing
            | KaraokeState::Downloading
            | KaraokeState::Ready
            | KaraokeState::Failed
            | KaraokeState::Cancelled => {}
        }
    }
    let modes = vec![KaraokeMode::Original, KaraokeMode::Instrumental];
    golden(
        "enums.json",
        Enums {
            karaoke_state: states,
            karaoke_mode: modes,
        },
    );
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct ServiceEnums {
    karaoke_connection: Vec<KaraokeConnectionState>,
    karaoke_auth: Vec<KaraokeAuthMode>,
}

fn service_reply(karaoke_service: KaraokeServiceView) -> QueryReply {
    QueryReply {
        schema_version: SCHEMA_VERSION,
        result: QueryResult::KaraokeService { karaoke_service },
    }
}

#[test]
fn karaoke_service_protocol_matches_the_golden_documents() {
    golden(
        "command-save-service.json",
        command(KaraokeAction::SaveService {
            service_url: "http://127.0.0.1:41235".to_owned(),
            token: KaraokeTokenEdit::Set {
                token: "verify-token".to_owned(),
            },
        }),
    );
    golden(
        "command-save-service-keep.json",
        command(KaraokeAction::SaveService {
            service_url: String::new(),
            token: KaraokeTokenEdit::Keep {},
        }),
    );
    golden(
        "command-test-connection.json",
        command(KaraokeAction::TestConnection {}),
    );
    golden(
        "query-karaoke-service.json",
        QueryEnvelope {
            schema_version: SCHEMA_VERSION,
            query: Query::KaraokeService {},
        },
    );
    golden(
        "query-reply-service-connected.json",
        service_reply(KaraokeServiceView {
            service_url: Some("http://127.0.0.1:41235".to_owned()),
            has_token: true,
            token_hint: Some("••••3f9a".to_owned()),
            connection: KaraokeConnectionState::Connected,
            auth: Some(KaraokeAuthMode::MachineBearer),
            message: "Connected · Service token".to_owned(),
            detail: None,
            can_test: true,
        }),
    );
    golden(
        "query-reply-service-not-set-up.json",
        service_reply(KaraokeServiceView {
            service_url: None,
            has_token: false,
            token_hint: None,
            connection: KaraokeConnectionState::NotSetUp,
            auth: None,
            message: "Karaoke service is not set up".to_owned(),
            detail: Some("Enter the service URL to turn karaoke on".to_owned()),
            can_test: true,
        }),
    );
    let connection = vec![
        KaraokeConnectionState::NotSetUp,
        KaraokeConnectionState::Untested,
        KaraokeConnectionState::Testing,
        KaraokeConnectionState::Connected,
        KaraokeConnectionState::Unreachable,
        KaraokeConnectionState::Unauthorized,
        KaraokeConnectionState::Unexpected,
    ];
    for state in &connection {
        match state {
            KaraokeConnectionState::NotSetUp
            | KaraokeConnectionState::Untested
            | KaraokeConnectionState::Testing
            | KaraokeConnectionState::Connected
            | KaraokeConnectionState::Unreachable
            | KaraokeConnectionState::Unauthorized
            | KaraokeConnectionState::Unexpected => {}
        }
    }
    let auth = vec![
        KaraokeAuthMode::TrustedLan,
        KaraokeAuthMode::MachineBearer,
        KaraokeAuthMode::ExtensionToken,
        KaraokeAuthMode::ClerkUser,
        KaraokeAuthMode::Public,
        KaraokeAuthMode::Other,
    ];
    golden(
        "service-enums.json",
        ServiceEnums {
            karaoke_connection: connection,
            karaoke_auth: auth,
        },
    );
}
