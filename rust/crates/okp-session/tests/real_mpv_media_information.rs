mod common;

use std::fs;
use std::path::Path;

use common::{engine_lock, headless_config, wait_for, write_media_fixture};
use okp_session::Session;
use okp_session::media_info::MediaInfoSheet;
use okp_session::protocol::{
    Command, DispatchResult, MediaSource, Query, QueryResult, SeekMode, SeekPrecision, SourceKind,
};
use okp_test_fixtures::unique_temp_dir;

fn information(session: &Session) -> Option<MediaInfoSheet> {
    match session.query(&Query::MediaInformation {
        app_build: "1.0.0 (test)".to_owned(),
        platform: "macOS / libmpv".to_owned(),
    }) {
        QueryResult::MediaInformation { information, .. } => information,
        other => panic!("expected media information: {other:?}"),
    }
}

fn open(session: &Session, path: &Path) {
    let reply = session.dispatch(&Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: path.to_string_lossy().into_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(reply, DispatchResult::Accepted { .. }),
        "{reply:?}"
    );
}

fn has_row(view: &MediaInfoSheet, section: &str, label: &str) -> bool {
    view.streams
        .iter()
        .any(|group| group.title == section && group.rows.iter().any(|row| row.label == label))
}

fn stat(view: &MediaInfoSheet, label: &str) -> Option<String> {
    view.stats
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.label == label)
        .map(|row| row.value.clone())
}

#[test]
fn media_information_reports_the_stream_codec_independently_of_the_decoder_label() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-media-codec");
    let video = root.path().join("raw-stream.y4m");
    let mut y4m = b"YUV4MPEG2 W32 H32 F24:1 Ip A1:1 C420jpeg\nFRAME\n".to_vec();
    y4m.resize(y4m.len() + 32 * 32 * 3 / 2, 128);
    fs::write(&video, y4m).unwrap();

    let session = Session::new(&headless_config(root.path())).unwrap();
    open(&session, &video);
    let mut codec = None;
    assert!(wait_for(|| {
        codec = information(&session)
            .and_then(|view| {
                view.streams
                    .into_iter()
                    .find(|section| section.title == "Video")
            })
            .and_then(|section| section.rows.into_iter().find(|row| row.label == "Codec"))
            .map(|row| row.value);
        codec.is_some()
    }));
    assert_eq!(codec.as_deref(), Some("RAWVIDEO"));
}

#[test]
fn media_information_follows_real_libmpv_streams_and_replaces_statistics() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-media-information");
    let chaptered = write_media_fixture(root.path());
    let audio = common::tone_fixture(root.path());
    let session = Session::new(&headless_config(root.path())).unwrap();
    open(&session, &chaptered);
    let mut first = None;
    assert!(wait_for(|| {
        first = information(&session).filter(|view| {
            has_row(view, "Chapters", "Count")
                && stat(view, "Position").is_some()
                && !view.track_groups.is_empty()
        });
        first.is_some()
    }));
    let first = first.unwrap();
    assert_eq!(
        first.title,
        chaptered.file_name().unwrap().to_string_lossy()
    );
    assert!(has_row(&first, "Audio", "Codec"));
    assert!(has_row(&first, "File", "Container"));
    // As on Linux, the footer and Copy all carry the path the user opened.
    let path = chaptered.to_string_lossy().into_owned();
    assert_eq!(first.path.as_deref(), Some(path.as_str()));
    assert!(first.clipboard_text.contains(&format!("Path: {path}")));
    assert!(first.clipboard_text.starts_with(
        "OK Player Media Information\nApp: OK Player 1.0.0 (test)\nPlatform: macOS / libmpv\n"
    ));

    let reply = session.dispatch(&Command::Seek {
        seconds: 1.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert!(matches!(reply, DispatchResult::Accepted { .. }));
    assert!(wait_for(|| information(&session).is_some_and(|view| stat(
        &view, "Position"
    )
    .as_deref()
        == Some("1.0 s"))));

    open(&session, &audio);
    let mut second = None;
    assert!(wait_for(|| {
        second = information(&session)
            .filter(|view| view.title == audio.file_name().unwrap().to_string_lossy());
        second.is_some()
    }));
    let second = second.unwrap();
    assert!(has_row(&second, "Audio", "Codec"));
    assert!(!has_row(&second, "Chapters", "Count"));
}
