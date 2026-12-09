//! The session playlist over the real libmpv: a local open lists its folder,
//! and the end of a file plays the next one.

mod common;

use std::path::Path;

use common::{engine_lock, headless_config, wait_for, write_two_audio_fixture};
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, MediaSource, PlaylistState, Query, QueryResult, SessionSnapshot,
    SourceKind, Status,
};
use okp_test_fixtures::unique_temp_dir;

fn open(path: &Path) -> Command {
    Command::Open {
        source: MediaSource {
            kind: SourceKind::Local,
            location: path.to_string_lossy().into_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    }
}

fn playlist(session: &Session) -> PlaylistState {
    match session.query(&Query::Playlist {}) {
        QueryResult::Playlist { playlist } => playlist,
        other => panic!("expected the playlist, got {other:?}"),
    }
}

fn location(snapshot: &SessionSnapshot) -> Option<&str> {
    snapshot
        .source
        .as_ref()
        .map(|source| source.location.as_str())
}

#[test]
fn the_next_file_of_the_folder_plays_when_the_first_one_ends() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-auto-advance");
    // Two 2-second tones, first.wav and second.wav, beside an EDL that is not
    // media and stays out of the playlist.
    write_two_audio_fixture(root.path());
    let first = root.path().join("first.wav");
    let second = root.path().join("second.wav");
    let first_location = first.to_string_lossy().into_owned();
    let second_location = second.to_string_lossy().into_owned();

    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let reply = session.dispatch(&open(&first));
    assert!(
        matches!(reply, DispatchResult::Accepted { .. }),
        "{reply:?}"
    );

    let mut state = playlist(&session);
    assert!(
        wait_for(|| {
            state = playlist(&session);
            !state.scanning && state.items.len() == 2
        }),
        "the folder never filled in: {state:?}"
    );
    let items: Vec<_> = state
        .items
        .iter()
        .map(|entry| entry.source.location.as_str())
        .collect();
    assert_eq!(items, [first_location.as_str(), second_location.as_str()]);
    assert_eq!(state.current_index, Some(0));

    // The headless config pauses on load; play the first tone at four times
    // speed so it ends quickly.
    assert!(
        wait_for(|| session.snapshot().status == Status::Paused),
        "{:?}",
        session.snapshot()
    );
    assert!(matches!(
        session.dispatch(&Command::SetSpeed { speed: 4.0 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: false }),
        DispatchResult::Accepted { .. }
    ));

    let mut snapshot = session.snapshot();
    assert!(
        wait_for(|| {
            snapshot = session.snapshot();
            location(&snapshot) == Some(second_location.as_str())
                && matches!(snapshot.status, Status::Playing | Status::Ended)
        }),
        "the second file never played: {snapshot:?}"
    );
    assert_eq!(playlist(&session).current_index, Some(1));

    // The last file ends and, with repeat off, nothing follows.
    assert!(
        wait_for(|| {
            snapshot = session.snapshot();
            snapshot.status == Status::Ended
        }),
        "the second file never ended: {snapshot:?}"
    );
    assert_eq!(location(&snapshot), Some(second_location.as_str()));
    assert_eq!(playlist(&session).current_index, Some(1));
}

#[test]
fn real_mpv_repeat_one_auto_advance_off_and_m3u_round_trip() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-modes-m3u");
    write_two_audio_fixture(root.path());
    let first = root.path().join("first.wav");
    let second = root.path().join("second.wav");
    let first_location = first.to_string_lossy().into_owned();
    let second_location = second.to_string_lossy().into_owned();

    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    assert!(matches!(
        session.dispatch(&open(&first)),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| {
        let state = playlist(&session);
        !state.scanning && state.items.len() == 2
    }));
    assert!(wait_for(|| session.snapshot().status == Status::Paused));

    // Save M3U, then disable auto-advance and enable Repeat=One: EOF replays first.wav.
    let saved_path = root.path().join("roundtrip");
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: okp_session::protocol::PlaylistAction::SavePlaylist {
                path: saved_path.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::Applied {}
    );
    let m3u_file = root.path().join("roundtrip.m3u");
    assert!(m3u_file.is_file());

    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: okp_session::protocol::PlaylistAction::SetAutoAdvance { enabled: false },
        }),
        DispatchResult::Applied {}
    );
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: okp_session::protocol::PlaylistAction::SetRepeat {
                mode: okp_session::protocol::RepeatMode::One,
            },
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&Command::SetSpeed { speed: 2.0 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(matches!(
        session.dispatch(&Command::SetPaused { paused: false }),
        DispatchResult::Accepted { .. }
    ));
    // Wait until it advances past 0.8s, then let Repeat=One reload back near 0s.
    let mut peak = 0.0_f64;
    assert!(wait_for(|| {
        if let Some(t) = session.snapshot().time_pos {
            peak = peak.max(t);
        }
        peak >= 0.8
    }));
    assert!(wait_for(|| {
        let snap = session.snapshot();
        location(&snap) == Some(first_location.as_str())
            && snap.status == Status::Playing
            && snap.time_pos.is_some_and(|t| t + 0.3 < peak)
    }));

    // Turn Repeat=Off with Auto-advance=Off: real EOF stops on first.wav without advancing.
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: okp_session::protocol::PlaylistAction::SetRepeat {
                mode: okp_session::protocol::RepeatMode::Off,
            },
        }),
        DispatchResult::Applied {}
    );
    assert!(matches!(
        session.dispatch(&Command::SetSpeed { speed: 4.0 }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    assert_eq!(
        location(&session.snapshot()),
        Some(first_location.as_str()),
        "Auto-advance off must not advance to second.wav"
    );

    // Reopen the saved M3U and confirm ordered sources round-trip.
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: okp_session::protocol::PlaylistAction::Open {
                sources: vec![MediaSource {
                    kind: SourceKind::Local,
                    location: m3u_file.to_string_lossy().into_owned(),
                    path_bytes: None
                }],
                subtitles: Vec::new(),
            },
        }),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| {
        let state = playlist(&session);
        !state.scanning
            && state
                .items
                .iter()
                .map(|entry| entry.source.location.as_str())
                .collect::<Vec<_>>()
                == [first_location.as_str(), second_location.as_str()]
    }));
}
