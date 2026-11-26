use okp_core::media_info::{InfoSection, InfoTrack, MediaInfo, MediaInformation};
use okp_core::player::TrackKind;
use okp_session::SCHEMA_VERSION;
use okp_session::protocol::{Query, QueryEnvelope, QueryReply, QueryResult, Status};
use serde_json::{Value, from_slice, to_value};

#[test]
fn media_information_wire_uses_the_same_typed_projection_as_swift() {
    let query = QueryEnvelope {
        schema_version: SCHEMA_VERSION,
        query: Query::MediaInformation {},
    };
    let expected = read_fixture(include_bytes!("../fixtures/media_information/query.json"));
    assert_eq!(to_value(query).unwrap(), expected);

    let mut container = InfoSection::new("File");
    container.add("Container", "Matroska / WebM");
    let mut video = InfoSection::new("Video");
    video.add("Resolution", "640 x 360");
    video.add("Pixel Format", "p010");
    video.add("Bit Depth", "10-bit");
    video.add("Decoder Surface", "VideoToolbox");
    let mut playback = InfoSection::new("Playback");
    playback.add("Position", "1.0 s");
    let snapshot = MediaInfo {
        title: "example.mkv".to_owned(),
        path: None,
        sections: vec![container, video, playback],
        tracks: vec![InfoTrack {
            id: 1,
            kind: TrackKind::Audio,
            selected: true,
            external: false,
            default: true,
            title: "English".to_owned(),
            detail: "Selected · eng · PCM · Default".to_owned(),
        }],
    };
    let reply = QueryReply {
        schema_version: SCHEMA_VERSION,
        result: QueryResult::MediaInformation {
            source_generation: 4,
            status: Status::Paused,
            information: Some(MediaInformation::project(
                &snapshot,
                Some(std::path::Path::new("example.mkv")),
            )),
        },
    };
    let expected = read_fixture(include_bytes!("../fixtures/media_information/reply.json"));
    assert_eq!(to_value(reply).unwrap(), expected);
}

fn read_fixture(json: &[u8]) -> Value {
    from_slice(json).expect("valid wire fixture")
}
