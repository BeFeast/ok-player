//! Where the lines of an ASS file stand when the viewer moves the subtitles or the controls lift
//! them, and what the size does to them: a line that the script has placed stays as it is.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::engine_lock;
use okp_mpv::{Mpv, MpvEvent};
use okp_session::ShownSubtitle;
use okp_session::text_direction::{Choice, TextDirection};
use okp_test_fixtures::unique_temp_dir;

const WIDTH: usize = 640;
const HEIGHT: usize = 360;

/// Red has a place of its own, blue stands at the top by its alignment, and green, at the bottom,
/// has neither.
const SCRIPT: &str = "[Script Info]
ScriptType: v4.00+
PlayResX: 640
PlayResY: 360

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans,28,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,1,0,0,0,100,100,0,0,1,0,0,2,10,10,20,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,{\\an7\\pos(30,120)\\c&H0000FF&}HARBOUR
Dialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,{\\an8\\c&HFF0000&}NOTE
Dialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,{\\c&H00FF00&}SPOKEN
";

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

/// The first and the last row and column of the letters in this colour, if there are any: red is 2,
/// green 1 and blue 0, as they lie in the picture.
fn place(picture: &[u8], colour: usize) -> Option<[usize; 4]> {
    let mut found: Option<[usize; 4]> = None;
    let width = picture.len() / 3 / HEIGHT;
    for (at, pixel) in picture.as_chunks::<3>().0.iter().enumerate() {
        let others = (0..3).filter(|other| *other != colour);
        if pixel[colour] > 170 && others.map(|other| pixel[other]).all(|value| value < 90) {
            let (row, column) = (at / width, at % width);
            let [top, bottom, left, right] = found.unwrap_or([row, row, column, column]);
            found = Some([
                top.min(row),
                bottom.max(row),
                left.min(column),
                right.max(column),
            ]);
        }
    }
    found
}

/// A dark film.
fn film(folder: &Path, rate: usize, frames: usize) -> PathBuf {
    let media = folder.join("Film.y4m");
    let mut film =
        format!("YUV4MPEG2 W{WIDTH} H{HEIGHT} F{rate}:1 Ip A1:1 C420jpeg\n").into_bytes();
    let mut frame = b"FRAME\n".to_vec();
    frame.resize(frame.len() + WIDTH * HEIGHT, 0x20);
    frame.resize(frame.len() + WIDTH * HEIGHT / 2, 0x80);
    film.extend(frame.repeat(frames));
    fs::write(&media, film).unwrap();
    media
}

/// #1806: a change of the layout after the choice makes libmpv read the file again, and the lines
/// that begin with the film, but for the last of them, are gone.
#[test]
fn an_ass_file_chosen_after_a_text_has_all_the_lines_it_begins_with() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-ass-choice");
    let media = film(root.path(), 5, 100);
    let text = root.path().join("Jellyfin-1.eng.srt");
    fs::write(&text, "1\n00:00:00,000 --> 00:01:00,000\nA text\n").unwrap();
    let script = root.path().join("Jellyfin-2.eng.ass");
    fs::write(&script, SCRIPT).unwrap();

    let seen = |before: bool| {
        let options = [("vo", "null"), ("ao", "null"), ("sub-auto", "no")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&media).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(error) = picture(&mpv) {
            if Instant::now() >= deadline {
                eprintln!("skipped: this libmpv takes no picture without a window: {error}");
                return None;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let subtitles = || {
            let mut tracks = mpv.observed_tracks();
            tracks.retain(|track| track.kind == okp_mpv::TrackKind::Subtitle);
            tracks
        };
        for (count, file) in [&text, &script].into_iter().enumerate() {
            mpv.add_server_subtitle(file.to_str().unwrap(), "eng")
                .unwrap();
            while subtitles().len() <= count {
                assert!(Instant::now() < deadline, "the file was not added");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let mut direction = TextDirection::new(Arc::new(|| {}));
        let set = |layout| mpv.set_subtitle_layout(layout).map_err(|it| it.to_string());
        for track in subtitles() {
            let (id, codec) = (track.id, track.codec.clone());
            if before {
                direction.before(1, Some(Choice::Track { id, codec }), false, set);
            }
            mpv.select_subtitle(Some(id)).unwrap();
            // As the player does with every poll, long enough to have read a file.
            for _ in 0..60 {
                direction.update(1, ShownSubtitle::among(&mpv.observed_tracks()), set);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let picture = picture(&mpv).unwrap();
        Some([2, 0, 1].map(|colour| place(&picture, colour).is_some()))
    };
    let Some(late) = seen(false) else { return };
    eprintln!("with the layout after the choice: red, blue and green are there: {late:?}");
    let early = seen(true).unwrap();
    eprintln!("with the layout before the choice: {early:?}");
    assert_eq!(early, [true; 3]);
}

#[test]
fn a_line_with_a_place_of_its_own_stays_there() {
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-ass-place");
    let media = film(root.path(), 25, 50);
    let script = root.path().join("Film.ass");
    fs::write(&script, SCRIPT).unwrap();

    let options = [
        ("vo", "null"),
        ("ao", "null"),
        ("pause", "yes"),
        ("sub-auto", "no"),
        ("sid", "1"),
        ("sub-files", script.to_str().unwrap()),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    mpv.start_event_pump_without_audio_devices();
    mpv.load_file(&media).unwrap();
    // The film takes a moment to open. An engine that never gives a picture cannot be asked.
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(error) = picture(&mpv) {
        if Instant::now() >= deadline {
            eprintln!("skipped: this libmpv takes no picture without a window: {error}");
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    // The answer to a change comes a moment later.
    let until = |what: &str, done: &dyn Fn([[usize; 4]; 3]) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let seen = picture(&mpv).unwrap_or_default();
            let places = [2, 0, 1].map(|colour| place(&seen, colour));
            if let [Some(red), Some(blue), Some(green)] = places
                && done([red, blue, green])
            {
                return [red, blue, green];
            }
            assert!(Instant::now() < deadline, "{what}: {places:?}");
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    let [red, blue, green] = until("the lines are on the screen", &|_| true);
    eprintln!("as written: red {red:?}, blue {blue:?}, green {green:?}");
    assert!(
        red[0].abs_diff(120) < 20 && red[2].abs_diff(30) < 10,
        "{red:?}"
    );
    assert!(green[0] > HEIGHT * 3 / 4, "{green:?}");

    // The setting of the viewer, and the lift over the controls, come this way.
    for position in [80.0, 55.0, 100.0] {
        mpv.set_subtitle_position_async(position).unwrap();
        // The engine counts from the lower margin of the script, 20 rows above the edge.
        let wanted = (HEIGHT - 20) as f64 * (100.0 - position) / 100.0;
        let moved = until("the spoken line has moved", &|[_, _, now]| {
            (green[0] as f64 - now[0] as f64 - wanted).abs() < 6.0
        });
        eprintln!("at {position}: {moved:?}");
        assert_eq!(moved[0], red, "the placed line at {position}");
        assert_eq!(moved[1], blue, "the line at the top at {position}");
    }

    mpv.set_subtitle_scale(1.5).unwrap();
    let height = |place: [usize; 4]| place[1] - place[0];
    let larger = until("the spoken line is larger", &|[_, _, now]| {
        height(now) > height(green) * 5 / 4
    });
    eprintln!("with 150 %: {larger:?}");
    // What the script has placed is a sign in the picture: it keeps its size too.
    assert_eq!(larger[0], red, "the placed line with 150 %");
}
