//! A subtitle stays on the screen of a paused film when the viewer chooses another one, although
//! its layout may have to change: libmpv 0.40 and 0.41 lose it after two changes.

mod common;

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::engine_lock;
use okp_mpv::{Mpv, MpvEvent};
use okp_session::ShownSubtitle;
use okp_session::text_direction::TextDirection;
use okp_test_fixtures::unique_temp_dir;

/// The picture with its subtitles, once it stays the same.
fn picture(mpv: &Mpv, path: &Path) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut last, mut same) = (Vec::new(), 0);
    while same < 3 {
        assert!(Instant::now() < deadline, "no picture stays");
        let _ = fs::remove_file(path);
        mpv.screenshot_to_file_async(path, true).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let now = fs::read(path).unwrap_or_default();
        same = if !now.is_empty() && now == last {
            same + 1
        } else {
            0
        };
        last = now;
    }
    last
}

#[test]
fn a_choice_in_a_pause_leaves_the_subtitles_on_the_screen() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-subtitle-layout");
    let media = root.path().join("Film.ppm");
    let mut film = b"P6\n640 360\n255\n".to_vec();
    film.resize(film.len() + 640 * 360 * 3, 0x20);
    fs::write(&media, film).unwrap();
    // Both are typed for players that lay every line out from the left.
    let files = [".שלום, עולם", ".לילה טוב"].map(|line| {
        let path = root.path().join(format!("{}.srt", line.len()));
        fs::write(&path, format!("1\n00:00:00,000 --> 00:01:00,000\n{line}\n")).unwrap();
        path.to_str().unwrap().to_owned()
    });
    let shot = root.path().join("shown.png");

    // What is on the screen after each choice, and whether the layouts are sent at all.
    let shown = |follows: bool| {
        let options = [
            ("vo", "null"),
            ("ao", "null"),
            ("pause", "yes"),
            ("image-display-duration", "inf"),
            ("sub-auto", "no"),
            ("sid", "1"),
            ("sub-files", &files.join(":")),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&media).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mpv
            .take_lifecycle_events()
            .iter()
            .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        {
            assert!(Instant::now() < deadline, "film failed to open");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut direction = TextDirection::new(Arc::new(|| {}));
        let sent = Cell::new(0);
        // As the player does with every poll, long enough to have read a file.
        let mut poll = || {
            for _ in 0..30 {
                let tracks = ShownSubtitle::among(&mpv.observed_tracks());
                direction.update(1, tracks, |layout| {
                    sent.set(sent.get() + 1);
                    if follows {
                        mpv.set_subtitle_layout(layout).unwrap();
                    }
                    Ok(())
                });
                std::thread::sleep(Duration::from_millis(10));
            }
            picture(&mpv, &shot)
        };
        poll();
        // Every track has been chosen once: libmpv reads the files again while one has not.
        mpv.select_subtitle(Some(2)).unwrap();
        poll();
        let mut screen = Vec::new();
        for (first, second) in [
            (Some(1), None),
            (Some(2), None),
            (Some(2), Some(1)),
            (Some(2), None),
            (None, None),
        ] {
            mpv.select_secondary_subtitle(second).unwrap();
            mpv.select_subtitle(first).unwrap();
            screen.push(poll());
        }
        assert!(sent.get() > 0, "the files need another layout");
        let nothing = screen.pop().unwrap();
        screen
            .iter()
            .map(|picture| *picture != nothing)
            .collect::<Vec<_>>()
    };
    if shown(false) != [true; 4] {
        eprintln!("skipped: this libmpv loses the subtitles of a paused picture by itself");
        return;
    }
    assert_eq!(shown(true), [true; 4]);
}
