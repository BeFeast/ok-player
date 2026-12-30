//! A subtitle stays on the screen of a paused film when the viewer chooses another one, although
//! its layout may have to change: libmpv 0.40 and 0.41 lose it after two changes.

mod common;

use std::cell::Cell;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::engine_lock;
use okp_mpv::{Mpv, MpvEvent};
use okp_session::ShownSubtitle;
use okp_session::text_direction::TextDirection;
use okp_test_fixtures::unique_temp_dir;

/// One picture with its subtitles, as pixels: the libmpv of the Mac app has no encoder to write a
/// file with. The answer of the command brings it, or says that this engine cannot take one.
fn picture(mpv: &Mpv) -> Result<Vec<u8>, String> {
    static REQUESTS: AtomicU64 = AtomicU64::new(7000);
    let request = REQUESTS.fetch_add(1, Ordering::Relaxed);
    mpv.screenshot_raw_async_with_userdata(true, request)
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for event in mpv.take_lifecycle_events() {
            match event {
                MpvEvent::ScreenshotRawReply { request_id, frame } if request_id == request => {
                    let width = frame.width as usize * 4;
                    let rows = frame.bgr0.chunks(frame.stride);
                    // The fourth byte of a pixel and the end of a row say nothing.
                    return Ok(rows
                        .take(frame.height as usize)
                        .flat_map(|row| row[..width].as_chunks::<4>().0)
                        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                        .collect());
                }
                MpvEvent::CommandReply { request_id, error }
                    if request_id == request && error < 0 =>
                {
                    return Err(okp_mpv::error_description(error));
                }
                _ => {}
            }
        }
        if Instant::now() >= deadline {
            return Err("no answer within 10 seconds".to_owned());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The picture once it stays the same. An error when this engine never gave one.
fn steady_picture(mpv: &Mpv) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let (mut last, mut same, mut taken, mut changes) = (Err("not asked".to_owned()), 0, 0, 0);
    let mut ever = false;
    loop {
        let now = picture(mpv);
        taken += 1;
        if now.is_ok() && now == last {
            same += 1;
        } else {
            (same, changes) = (0, changes + 1);
        }
        ever |= now.is_ok();
        last = now;
        if same == 3 {
            return last;
        }
        if Instant::now() >= deadline && !ever {
            return last;
        }
        assert!(
            Instant::now() < deadline,
            "no picture stays: {taken} taken, {changes} times another one, the last {}",
            match &last {
                Ok(pixels) => format!("of {} bytes", pixels.len()),
                Err(error) => format!("failed: {error}"),
            }
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_choice_in_a_pause_leaves_the_subtitles_on_the_screen() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-subtitle-layout");
    // A video and not a still picture, whose subtitles libmpv before 0.38 loses after any choice.
    let media = root.path().join("Film.y4m");
    let mut film = b"YUV4MPEG2 W640 H360 F5:1 Ip A1:1 C420jpeg\n".to_vec();
    let mut frame = b"FRAME\n".to_vec();
    frame.resize(frame.len() + 640 * 360, 0x20);
    frame.resize(frame.len() + 640 * 360 / 2, 0x80);
    film.extend(frame.repeat(50));
    fs::write(&media, film).unwrap();
    // Both are typed for players that lay every line out from the left.
    let files = [".שלום, עולם", ".לילה טוב"].map(|line| {
        let path = root.path().join(format!("{}.srt", line.len()));
        fs::write(&path, format!("1\n00:00:00,000 --> 00:01:00,000\n{line}\n")).unwrap();
        path.to_str().unwrap().to_owned()
    });

    // What is on the screen after each choice, and whether the layouts are sent at all.
    let shown = |follows: bool| -> Result<Vec<bool>, String> {
        let options = [
            ("vo", "null"),
            ("ao", "null"),
            ("pause", "yes"),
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
        // An engine that can take no picture at all says so here, before anything is chosen.
        steady_picture(&mpv)?;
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
            steady_picture(&mpv).expect("this engine has given a picture before")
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
        let seen = screen.iter().map(|picture| *picture != nothing);
        Ok(seen.collect::<Vec<_>>())
    };
    match shown(false) {
        Err(error) => {
            eprintln!("skipped: this libmpv takes no picture without a window: {error}");
            return;
        }
        Ok(seen) if seen != [true; 4] => {
            eprintln!("skipped: this libmpv loses the subtitles of a paused picture by itself");
            return;
        }
        Ok(_) => {}
    }
    assert_eq!(shown(true).unwrap(), [true; 4]);
    eprintln!("the lines stayed after each choice");
}
