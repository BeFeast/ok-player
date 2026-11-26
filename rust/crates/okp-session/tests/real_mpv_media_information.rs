mod common;

use std::path::Path;

use common::{engine_lock, headless_config, wait_for, write_media_fixture};
use okp_core::media_info::MediaInformation;
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, MediaSource, Query, QueryResult, SeekMode, SeekPrecision, SourceKind,
};
use okp_test_fixtures::unique_temp_dir;

fn information(session: &Session) -> Option<MediaInformation> {
    match session.query(&Query::MediaInformation {}) {
        QueryResult::MediaInformation { information, .. } => information,
        other => panic!("expected media information: {other:?}"),
    }
}

fn open(session: &Session, path: &Path) {
    let reply = session.dispatch(&Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: path.to_string_lossy().into_owned(),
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

fn has_row(view: &MediaInformation, section: &str, label: &str) -> bool {
    view.summary
        .iter()
        .chain(&view.streams)
        .chain(&view.statistics)
        .any(|group| group.title == section && group.rows.iter().any(|row| row.label == label))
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
                && has_row(view, "Performance", "Position")
                && !view.tracks.is_empty()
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
    assert!(!first.clipboard_text.contains(root.path().to_str().unwrap()));

    let reply = session.dispatch(&Command::Seek {
        seconds: 1.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    assert!(matches!(reply, DispatchResult::Accepted { .. }));
    assert!(wait_for(|| information(&session).is_some_and(|view| view
        .statistics
        .iter()
        .flat_map(|section| &section.rows)
        .any(|row| row.label == "Position" && row.value == "1.0 s"))));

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
