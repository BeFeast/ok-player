//! A film on this computer whose picture is not there yet: the clock is at the target of a seek, and
//! that is the place of the viewer, whatever they do next. With a real headless libmpv.
mod common;

use common::{WAIT_LIMIT, engine_lock, headless_config, wait_for, write_tone};
use okp_session::Session;
use okp_session::playlist::PlaylistAction;
use okp_session::protocol::{Command, MediaSource, SeekMode, SeekPrecision, Status};
use okp_test_fixtures::unique_temp_dir;
use std::path::Path;
use std::time::{Duration, Instant};

const TARGET: f64 = 30.0;

/// One key picture only, so an exact seek decodes everything in front of its target.
fn write_film(path: &Path) {
    let ffmpeg = std::env::var_os("OKP_VERIFY_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let made = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=s=1280x720:r=25:d=40")
        .args(["-c:v", "mpeg4", "-q:v", "6", "-g", "2000"])
        .args(["-sc_threshold", "1000000000"])
        .arg(path)
        .status();
    assert!(made.expect("ffmpeg starts").success());
}

fn open(session: &Session, film: &Path) {
    let action = PlaylistAction::Open {
        sources: vec![MediaSource::local(film)],
        subtitles: Default::default(),
    };
    session.dispatch(&Command::Playlist { action });
    let source = Some(MediaSource::local(film));
    let opened = wait_for(|| {
        let shown = session.snapshot();
        shown.status == Status::Paused && shown.source == source && shown.time_pos.is_some()
    });
    assert!(opened, "{:?}", session.snapshot());
}

fn seek(session: &Session, seconds: f64) {
    session.dispatch(&Command::Seek {
        seconds,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
}

/// Returns while the clock is at the target and the picture is not there yet.
fn seek_and_see_the_clock(session: &Session) {
    let since = Instant::now();
    while since.elapsed() < WAIT_LIMIT {
        seek(session, TARGET);
        loop {
            let shown = session.snapshot();
            let there = shown.time_pos.is_some_and(|at| (at - TARGET).abs() < 0.2);
            match (there, shown.seeking) {
                (true, true) => return,
                (true, false) => break,
                _ => assert!(since.elapsed() < WAIT_LIMIT, "{shown:?}"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // The picture was there before anybody looked.
        seek(session, 0.0);
        let back = || {
            let shown = session.snapshot();
            !shown.seeking && shown.time_pos.is_some_and(|at| at < 1.0)
        };
        assert!(wait_for(back));
    }
    panic!("the seek was never seen under way");
}

/// The place that History has on the disk for the film.
fn place(root: &Path, film: &Path) -> Option<f64> {
    fn find<'a>(json: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        let map = json.as_object()?;
        map.get(key)
            .or_else(|| map.values().find_map(|value| find(value, key)))
    }
    let text = std::fs::read_to_string(root.join("data").join("history.json")).ok()?;
    let json = serde_json::from_str(&text).ok()?;
    find(&json, film.to_str()?)?["position"].as_f64()
}

#[test]
fn a_film_that_is_left_before_the_picture_arrives_keeps_the_place_on_the_clock() {
    let _lock = engine_lock();
    let films = unique_temp_dir("okp-place-films");
    let film = films.path().join("film.mkv");
    let other = films.path().join("other.wav");
    write_film(&film);
    write_tone(&other, 5);
    let near = |at: f64| (at - TARGET).abs() < 0.5;
    for leaves in ["close", "another file", "quit"] {
        let dir = unique_temp_dir("okp-place");
        let session = Session::new(&headless_config(dir.path())).unwrap();
        session.set_quit_save_timeout(WAIT_LIMIT);
        open(&session, &film);
        seek_and_see_the_clock(&session);
        match leaves {
            "close" => drop(session.dispatch(&Command::Close {})),
            "another file" => open(&session, &other),
            _ => drop(session.dispatch(&Command::CloseForQuit {
                queue_incomplete: false,
            })),
        }
        let kept = wait_for_place(|| place(dir.path(), &film), near);
        assert!(kept.is_some_and(near), "{leaves}: {kept:?}");
        drop(session);
        if leaves == "quit" {
            let session = Session::new(&headless_config(dir.path())).unwrap();
            session.dispatch(&Command::RestoreQueue {});
            let back = wait_for_place(|| session.snapshot().time_pos, near);
            assert!(back.is_some_and(near), "the next start: {back:?}");
        }
    }
}

/// The last answer: the right one as soon as it is there, any other after ten seconds.
fn wait_for_place(read: impl Fn() -> Option<f64>, near: impl Fn(f64) -> bool) -> Option<f64> {
    let since = Instant::now();
    loop {
        let at = read();
        if at.is_some_and(&near) || since.elapsed() > Duration::from_secs(10) {
            return at;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
