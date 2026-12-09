use okp_core::media_info::{InfoSection, InfoTrack, MediaInfo};
use okp_core::player::TrackKind;
use okp_session::SCHEMA_VERSION;
use okp_session::media_info::{MediaInfoInput, MediaInfoSheet};
use okp_session::protocol::{Query, QueryEnvelope, QueryReply, QueryResult, Status};
use serde_json::{Value, from_slice, to_value};

#[test]
fn media_information_wire_carries_the_session_sheet_swift_renders() {
    let query = QueryEnvelope {
        schema_version: SCHEMA_VERSION,
        query: Query::MediaInformation {
            app_build: "1.4.0 (abc1234)".to_owned(),
            platform: "macOS / libmpv".to_owned(),
        },
    };
    let expected = read_fixture(include_bytes!("../fixtures/media_information/query.json"));
    assert_eq!(to_value(&query).unwrap(), expected);
    assert_eq!(
        serde_json::from_value::<QueryEnvelope>(expected).unwrap(),
        query
    );

    let mut container = InfoSection::new("File");
    container.add("Container", "Matroska / WebM");
    let mut video = InfoSection::new("Video");
    video.add("Resolution", "640 x 360");
    video.add("Pixel Format", "p010");
    video.add("Bit Depth", "10-bit");
    let mut tags = InfoSection::new("Tags");
    tags.add("Title", "Example");
    let mut playback = InfoSection::new("Playback");
    playback.add("Position", "1.0 s");
    playback.add("Dropped Frames", "0");
    let snapshot = MediaInfo {
        title: "Example".to_owned(),
        path: Some("/media/example.mkv".to_owned()),
        sections: vec![container, video, tags, playback],
        tracks: vec![InfoTrack {
            id: 1,
            kind: TrackKind::Audio,
            selected: true,
            external: false,
            default: true,
            title: "English".to_owned(),
            detail: "eng · PCM".to_owned(),
        }],
    };
    let reply = QueryReply {
        schema_version: SCHEMA_VERSION,
        result: QueryResult::MediaInformation {
            source_generation: 4,
            status: Status::Paused,
            information: Some(MediaInfoSheet::from_input(&MediaInfoInput {
                info: &snapshot,
                display_title: None,
                hdr_handling: None,
                app_build: "1.4.0 (abc1234)",
                platform: "macOS / libmpv",
            })),
        },
    };
    let expected = read_fixture(include_bytes!("../fixtures/media_information/reply.json"));
    assert_eq!(to_value(&reply).unwrap(), expected);
}

/// An older shell's empty query still decodes.
#[test]
fn an_empty_media_information_query_still_decodes() {
    let query: Query = serde_json::from_str(r#"{"media_information":{}}"#).unwrap();
    assert_eq!(
        query,
        Query::MediaInformation {
            app_build: String::new(),
            platform: String::new(),
        }
    );
}

fn read_fixture(json: &[u8]) -> Value {
    from_slice(json).expect("valid wire fixture")
}
