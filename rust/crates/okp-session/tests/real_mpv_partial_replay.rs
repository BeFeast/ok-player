//! A copy that is still downloading, played by a real libmpv (#1130).
//!
//! The engine decides what happens where the downloaded part of a video ends, so the
//! boundary rule is checked against it: left alone it plays on without a picture and
//! reports no end; given the boundary of the cache it ends there, with the position
//! the network open continues from.
mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{engine_lock, headless_config, wait_for, write_tone};
use okp_core::media_download::DownloadJobId;
use okp_core::replay_cache::{PartialCopy, PartialCopyRules, ReplayCache, ReplayCacheStaging};
use okp_session::Session;
use okp_session::protocol::{Command, DispatchResult, EndReason, MediaSource, MpvOption, Status};
use okp_session::replay_cache::{PartialReplayBoundary, PartialReplayStep};
use okp_test_fixtures::unique_temp_dir;

/// A download caught inside the data of the sixth of the twelve one-second fragments
/// of the fixture: five seconds are whole on disk.
const INSIDE_FRAGMENT_DATA: usize = 5800;
/// A download caught inside the header of that sixth fragment.
const INSIDE_FRAGMENT_HEADER: usize = 5429;

/// A download caught in the middle: the audio finished, the video growing and
/// `video_bytes` long.
fn half_downloaded(root: &Path, video_bytes: usize) -> (ReplayCacheStaging, PartialCopy) {
    let cache = ReplayCache::open(root.join("replay-cache"), 1 << 24).expect("cache opens");
    let staging = cache
        .begin_download("https://example.com/long", DownloadJobId(1))
        .expect("staging");
    let directory = staging.download_target().staging_directory;
    let video = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okp-core/tests/fixtures/fragmented-video.mp4"),
    )
    .expect("video fixture");
    fs::write(directory.join("media.f1.mp4.part"), &video[..video_bytes]).expect("growing video");
    write_tone(&directory.join("media.f2.wav"), 12);
    let rules = PartialCopyRules {
        reader_blocks_rename: false,
        min_lead_seconds: 1.0,
        ..PartialCopyRules::for_this_platform()
    };
    let copy = staging
        .partial_copy(3.5, &rules)
        .expect("three and a half seconds in is on disk");
    (staging, copy)
}

/// Open the partial copy at `start` with these extra engine options.
fn open(root: &Path, copy: &PartialCopy, start: f64, options: &[(&str, String)]) -> Session {
    let mut config = headless_config(root);
    config.mpv_options.push(MpvOption {
        name: "audio-files".to_owned(),
        value: path_text(&copy.audio),
    });
    for (name, value) in options {
        config.mpv_options.push(MpvOption {
            name: (*name).to_owned(),
            value: value.clone(),
        });
    }
    let session = Session::new(&config).expect("libmpv starts");
    accepted(session.dispatch(&Command::Open {
        source: MediaSource::local(&copy.video),
        resume_from: Some(start),
        audio_track: None,
        subtitle_track: None,
    }));
    session
}

/// Play the partial copy from `start` with these extra engine options.
fn play(root: &Path, copy: &PartialCopy, start: f64, options: &[(&str, String)]) -> Session {
    let session = open(root, copy, start, options);
    let loaded = wait_for(|| {
        let snapshot = session.snapshot();
        matches!(snapshot.status, Status::Playing | Status::Paused) && snapshot.duration.is_some()
    });
    assert!(
        loaded,
        "the partial copy did not load: {:?} {:?}",
        session.snapshot(),
        session.drain_events()
    );
    accepted(session.dispatch(&Command::SetPaused { paused: false }));
    session
}

fn path_text(path: &Path) -> String {
    PathBuf::from(path)
        .into_os_string()
        .into_string()
        .expect("temporary paths are UTF-8")
}

fn accepted(reply: DispatchResult) {
    assert!(
        matches!(reply, DispatchResult::Accepted { .. }),
        "the session refused: {reply:?}"
    );
}

#[test]
fn a_partial_copy_shows_the_whole_duration_and_ends_at_the_boundary_of_the_cache() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-partial-replay-boundary");
    let (_staging, copy) = half_downloaded(root.path(), INSIDE_FRAGMENT_DATA);
    assert_eq!(copy.covered_seconds, 5.0);
    let boundary = PartialReplayBoundary::new(&copy);
    let end = boundary
        .engine_end()
        .expect("a partial copy has a boundary");

    // Leave most of the downloaded interval available for observing the clock.
    let session = play(root.path(), &copy, 0.5, &[("end", end.to_string())]);
    let duration = session.snapshot().duration.expect("duration");
    assert!(
        (duration - 12.0).abs() < 0.2,
        "the seek bar shows the whole video, not the downloaded part: {duration}"
    );
    assert!((boundary.duration_seconds() - duration).abs() < 0.2);

    let mut last_position: Option<f64> = None;
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            if snapshot.status == Status::Playing
                && let Some(position) = snapshot.time_pos
            {
                last_position = Some(last_position.map_or(position, |last| last.max(position)));
            }
            snapshot.status == Status::Ended && snapshot.end_reason == Some(EndReason::Eof)
        }),
        "playback stops at the boundary"
    );
    let last_position = last_position.expect("playback advanced before EOF");
    assert!(
        (3.0..=end + 0.1).contains(&last_position),
        "nothing past the boundary was played: {last_position}"
    );
    // The stop is not the end of the video: the open continues from the network there.
    let PartialReplayStep::Reopen { at } = boundary.ended(Some(last_position)) else {
        panic!("a boundary before the end of the video is not its end");
    };
    assert!((3.0..=end).contains(&at), "{at}");

    drop(session);
    root.close().expect("fixture directory is removed");
}

#[test]
fn without_the_boundary_the_engine_plays_past_the_downloaded_video_and_reports_no_end() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-partial-replay-unbounded");
    let (_staging, copy) = half_downloaded(root.path(), INSIDE_FRAGMENT_DATA);

    let session = play(root.path(), &copy, 4.0, &[]);
    // The video ran out at five seconds; the sound goes on and the engine calls it playing.
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Playing
                && snapshot
                    .time_pos
                    .is_some_and(|position| position > copy.covered_seconds + 1.0)
        }),
        "this is why a partial copy is never played without its boundary"
    );

    drop(session);
    root.close().expect("fixture directory is removed");
}

#[test]
fn the_engine_refuses_a_growing_video_that_ends_inside_a_fragment_header() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-partial-replay-header");
    // The rule cannot see this: the same five seconds are whole on disk, and the file
    // grows between the question and the load. The session takes the failed load to
    // the network instead.
    let (_staging, copy) = half_downloaded(root.path(), INSIDE_FRAGMENT_HEADER);
    assert_eq!(copy.covered_seconds, 5.0);

    let session = open(root.path(), &copy, 3.5, &[("end", "5".to_owned())]);
    assert!(
        wait_for(|| session.snapshot().status == Status::Ended),
        "{:?}",
        session.snapshot()
    );
    let snapshot = session.snapshot();
    assert_eq!(snapshot.end_reason, Some(EndReason::Error));
    assert_eq!(snapshot.duration, None);

    drop(session);
    root.close().expect("fixture directory is removed");
}
