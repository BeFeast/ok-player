//! Play that comes before the engine has its first picture (#1984), with a real libmpv. The player may
//! say that it plays only when the place moves.
mod common;

use common::{WAIT_LIMIT, engine_lock, headless_config, wait_for};
use okp_core::app::Platform;
use okp_session::Session;
use okp_session::playlist::PlaylistAction;
use okp_session::protocol::{Command, MediaSource, SeekMode, SeekPrecision, Status};
use okp_test_fixtures::unique_temp_dir;
use std::path::Path;
use std::time::{Duration, Instant};

/// One key picture only, so a start or a seek to a place decodes everything in front of it: the sound
/// output is open long before the first picture is there.
fn write_film(path: &Path) {
    let ffmpeg = std::env::var_os("OKP_VERIFY_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let made = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=1280x720:r=25:d=60")
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=d=60",
            "-c:v",
            "mpeg4",
            "-q:v",
            "6",
        ])
        .args(["-g", "2000", "-sc_threshold", "1000000000", "-c:a", "aac"])
        .arg(path)
        .status();
    assert!(made.expect("ffmpeg starts").success());
}

fn place(session: &Session) -> f64 {
    session.snapshot().time_pos.unwrap_or(-1.0)
}

const FAR: f64 = 40.0;

fn config(dir: &Path, platform: Platform) -> okp_session::protocol::SessionConfig {
    let mut config = headless_config(dir);
    config.app.platform = platform;
    // Still silent and without a device, but "null" alone tells the player that there is no output to
    // look after, and it would not do here what it does on a Mac.
    for option in &mut config.mpv_options {
        if option.name == "ao" {
            option.value = "null,".to_owned();
        }
    }
    config
}

fn seek(session: &Session, seconds: f64) {
    session.dispatch(&Command::Seek {
        seconds,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
}

fn open(session: &Session, film: &Path) {
    let action = PlaylistAction::Open {
        sources: vec![MediaSource::local(film)],
        subtitles: Default::default(),
    };
    session.dispatch(&Command::Playlist { action });
    assert!(wait_for(
        || session.snapshot().status == Status::Paused && place(session) >= 0.0
    ));
    assert!(wait_for(|| !session.snapshot().seeking));
}

fn pause(session: &Session, paused: bool) {
    session.dispatch(&Command::SetPaused { paused });
}

/// Whether the place moves within ten seconds, and what the player says then.
fn goes(session: &Session) -> (bool, f64, Status) {
    let from = place(session).max(FAR - 1.0);
    let moved = wait_for(|| place(session) > from + 2.0);
    let shown = session.snapshot();
    (moved, shown.time_pos.unwrap_or(-1.0), shown.status)
}

/// Play in the moment in which the engine has opened its sound output and has no picture yet. Its own
/// log tells, so this does not depend on how fast the computer is.
fn play_between_sound_and_picture(film: &Path, by: fn(&Session)) -> (bool, f64, Status) {
    let dir = unique_temp_dir("okp-early");
    let mut config = config(dir.path(), Platform::MacOs);
    let session = Session::new(&config).unwrap();
    session.set_quit_save_timeout(WAIT_LIMIT);
    open(&session, film);
    seek(&session, FAR);
    assert!(wait_for(
        || !session.snapshot().seeking && (place(&session) - FAR).abs() < 0.5
    ));
    session.dispatch(&Command::CloseForQuit {
        queue_incomplete: false,
    });
    drop(session);
    let log = dir.path().join("engine.log");
    for (name, value) in [("log-file", log.to_str().unwrap()), ("msg-level", "all=v")] {
        config.mpv_options.push(okp_session::protocol::MpvOption {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    let session = Session::new(&config).unwrap();
    session.dispatch(&Command::RestoreQueue {});
    let says = |what: &str| {
        let text = std::fs::read(&log).unwrap_or_default();
        text.windows(what.len()).any(|part| part == what.as_bytes())
    };
    let since = Instant::now();
    // Before the film counts as open the player takes no Play, and its button is off.
    while !says("AO: [") || session.snapshot().status != Status::Paused {
        assert!(since.elapsed() < WAIT_LIMIT, "no sound output");
        std::thread::sleep(Duration::from_micros(200));
    }
    let early = !says("playback restart complete");
    by(&session);
    let gone = goes(&session);
    println!("before the picture: {early}, {gone:?}");
    gone
}

#[test]
fn a_film_goes_when_play_comes_between_the_sound_output_and_the_first_picture() {
    let _lock = engine_lock();
    let films = unique_temp_dir("okp-early-films");
    let film = films.path().join("film.mkv");
    write_film(&film);
    let play: fn(&Session) = |session| pause(session, false);
    let thrice: fn(&Session) = |session| {
        for paused in [false, true, false] {
            pause(session, paused);
        }
    };
    for by in [play, play, play, thrice] {
        let (moved, at, status) = play_between_sound_and_picture(&film, by);
        assert!(moved, "stands at {at} and says {status:?}");
    }
}

#[test]
fn a_film_without_sound_goes_when_play_comes_early() {
    let _lock = engine_lock();
    let films = unique_temp_dir("okp-early-films");
    let (film, silent) = (
        films.path().join("film.mkv"),
        films.path().join("silent.mkv"),
    );
    write_film(&film);
    let ffmpeg = std::env::var_os("OKP_VERIFY_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let made = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-i"])
        .arg(&film)
        .args(["-an", "-c", "copy"])
        .arg(&silent)
        .status();
    assert!(made.expect("ffmpeg starts").success());
    for wait in [0, 50] {
        let (moved, at, status) =
            after_a_seek(&silent, Platform::MacOs, Duration::from_millis(wait));
        assert!(moved, "stands at {at} and says {status:?}");
    }
}

/// A seek on pause, and Play this long after it.
fn after_a_seek(film: &Path, platform: Platform, wait: Duration) -> (bool, f64, Status) {
    let dir = unique_temp_dir("okp-early");
    let session = Session::new(&config(dir.path(), platform)).unwrap();
    open(&session, film);
    seek(&session, FAR);
    std::thread::sleep(wait);
    pause(&session, false);
    goes(&session)
}
