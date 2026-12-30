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

/// What the viewer chooses: the first or the second subtitle, by its place in the list, or Off.
#[derive(Clone, Copy, Debug)]
enum Step {
    First(Option<usize>),
    Second(Option<usize>),
}

/// So many red, blue, green and white points are in the picture after each step. `before`: the
/// layout is there before the choice, as the session does it. None without any picture.
fn after_each(
    folder: &Path,
    paused: bool,
    before: bool,
    steps: &[Step],
) -> Option<Vec<[usize; 4]>> {
    let options = [
        ("vo", "null"),
        ("ao", "null"),
        ("sub-auto", "no"),
        ("pause", if paused { "yes" } else { "no" }),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    mpv.start_event_pump_without_audio_devices();
    mpv.load_file(&folder.join("Film.y4m")).unwrap();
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
    for (count, name) in [TEXT, STYLED].into_iter().enumerate() {
        let file = folder.join(name);
        mpv.add_server_subtitle(file.to_str().unwrap(), "eng")
            .unwrap();
        while subtitles().len() <= count {
            assert!(Instant::now() < deadline, "the file was not added");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let tracks = subtitles();
    let mut direction = TextDirection::new(Arc::new(|| {}));
    let set = |layout| mpv.set_subtitle_layout(layout).map_err(|it| it.to_string());
    let (mut first, mut second) = (None, None);
    let seen = steps.iter().map(|step| {
        let (Step::First(track) | Step::Second(track)) = *step;
        let choice = track.map(|at| Choice::Track {
            id: tracks[at].id,
            codec: tracks[at].codec.clone(),
        });
        let id = track.map(|at| tracks[at].id);
        let is_first = matches!(step, Step::First(_));
        let beside = if is_first { second } else { first };
        if before {
            direction.before(1, choice, beside.is_some(), set);
        }
        if is_first {
            first = id;
            mpv.select_subtitle(id).unwrap();
        } else {
            second = id;
            mpv.select_secondary_subtitle(id).unwrap();
        }
        // As the player does with every poll, long enough to have read a file.
        for _ in 0..60 {
            direction.update(1, ShownSubtitle::among(&mpv.observed_tracks()), set);
            std::thread::sleep(Duration::from_millis(10));
        }
        let picture = picture(&mpv).unwrap();
        let mut found = [0; 4];
        for [blue, green, red] in picture.as_chunks::<3>().0 {
            let is = |value: &u8| *value > 170;
            match (is(red), is(green), is(blue)) {
                (true, false, false) => found[0] += 1,
                (false, false, true) => found[1] += 1,
                (false, true, false) => found[2] += 1,
                (true, true, true) => found[3] += 1,
                _ => {}
            }
        }
        found
    });
    Some(seen.collect())
}

const TEXT: &str = "Jellyfin-1.eng.srt";
const STYLED: &str = "Jellyfin-2.eng.ass";

/// #1806: in the window of the Mac app, with a film of a server, lines that begin with the film were
/// gone when the layout changed after the choice. With the libmpv 0.36 of that app neither order
/// loses a line here, so this does not bring it out. With 0.37 the late change leaves a paused
/// picture without any line of the ASS file. The order of the session shows them all with both.
#[test]
fn an_ass_file_has_all_its_lines_whatever_was_on_before() {
    use Step::{First, Second};
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-ass-choice");
    film(root.path(), 5, 150);
    fs::write(
        root.path().join(TEXT),
        "1\n00:00:00,000 --> 00:01:00,000\nA text\n",
    )
    .unwrap();
    fs::write(root.path().join(STYLED), SCRIPT).unwrap();
    let (text, styled) = (Some(0), Some(1));
    let all = |found: &[usize; 4]| found[..3].iter().all(|points| *points > 0);

    for (way, paused, steps) in [
        ("a text before", false, vec![First(text), First(styled)]),
        (
            "to and fro in a pause",
            true,
            vec![First(text), First(styled), First(text), First(styled)],
        ),
        (
            "over Off in a pause",
            true,
            vec![First(text), First(None), First(styled)],
        ),
        (
            "it was the second one",
            false,
            vec![
                First(text),
                Second(styled),
                Second(None),
                First(None),
                First(styled),
            ],
        ),
    ] {
        let Some(late) = after_each(root.path(), paused, false, &steps) else {
            return;
        };
        let early = after_each(root.path(), paused, true, &steps).unwrap();
        eprintln!("{way}: red, blue, green and white after each choice");
        eprintln!("  the layout after it:  {late:?}");
        eprintln!("  the layout before it: {early:?}");
        for ((step, found), was) in steps.iter().zip(&early).zip(&late) {
            match step {
                First(Some(1)) => assert!(all(found), "{way}: {early:?}"),
                // libmpv 0.37 shows no text after an ASS file in a pause, in either order.
                First(Some(_)) => {
                    assert!(found[0] == 0, "{way}: {early:?}");
                    assert!(found[3] > 0 || was[3] == 0, "{way}: {late:?} {early:?}");
                }
                _ => {}
            }
        }
    }

    // libmpv shows the second subtitle as plain text, so its lines have no colours.
    let steps = [First(text), Second(styled)];
    let Some(late) = after_each(root.path(), false, false, &steps) else {
        return;
    };
    let early = after_each(root.path(), false, true, &steps).unwrap();
    eprintln!("as the second one:\n  after it:  {late:?}\n  before it: {early:?}");
    let points = |found: &[usize; 4]| found.iter().sum::<usize>();
    assert!(points(&early[1]) > points(&early[0]), "{early:?}");
    assert!(points(&early[1]) >= points(&late[1]), "{late:?} {early:?}");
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

/// #1809: the engine turns the subtitles of a film on by itself. Their layout is there before that,
/// so nothing changes afterwards and, with the libmpv 0.36 of the Mac app, no line that begins with
/// the film is lost, whatever the film before had. Only tracks inside the film lost lines there, and
/// only once it had played for a moment: a session can look that late.
#[test]
fn a_film_that_turns_its_subtitles_on_by_itself_has_all_their_lines() {
    use okp_mpv::SubtitleLayout::{FollowText, KeepAuthored};
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-layout-first");
    // Dark films of 30 seconds, with the lines of SCRIPT inside, and with two lines of text.
    let styled: &[u8] = include_bytes!("fixtures/ass-inside.mkv");
    let text: &[u8] = include_bytes!("fixtures/srt-inside.mkv");
    let films = [
        ("Styled.mkv", styled, KeepAuthored),
        ("Text.mkv", text, FollowText),
        ("Bare.y4m", &[], FollowText),
        ("Again.mkv", styled, KeepAuthored),
        ("Other.mkv", styled, KeepAuthored),
        ("Last.mkv", text, FollowText),
        ("Beside.y4m", &[], KeepAuthored),
        ("Offered.mkv", styled, KeepAuthored),
    ];
    let bare = film(root.path(), 5, 150);
    for (name, bytes, _) in films {
        let path = root.path().join(name);
        if bytes.is_empty() {
            fs::copy(&bare, path).unwrap();
        } else {
            fs::write(path, bytes).unwrap();
        }
    }
    fs::write(root.path().join("Beside.ass"), SCRIPT).unwrap();
    // It is in the menu and does not come on, though it is a file.
    fs::create_dir(root.path().join("Subs")).unwrap();
    let offered = "1\n00:00:00,000 --> 00:01:00,000\nOffered\n";
    fs::write(root.path().join("Subs/Offered.eng.srt"), offered).unwrap();
    let options =
        [("vo", "null"), ("ao", "null")].map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    if !mpv.offers_subtitle_text_direction() {
        return;
    }
    mpv.start_event_pump_without_audio_devices();
    let mut direction = TextDirection::new(Arc::new(|| {}));
    for (generation, (name, _, layout)) in (1..).zip(films) {
        mpv.load_file(&root.path().join(name)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !mpv
            .take_lifecycle_events()
            .iter()
            .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        {
            assert!(Instant::now() < deadline, "{name} did not open");
            std::thread::sleep(Duration::from_millis(5));
        }
        let as_it_loaded = mpv.subtitle_layout();
        let subtitles = |it: &okp_mpv::Track| it.kind == okp_mpv::TrackKind::Subtitle;
        let count = mpv.observed_tracks().into_iter().filter(subtitles).count();
        let wanted = match name {
            "Offered.mkv" => 2,
            "Bare.y4m" => 0,
            _ => 1,
        };
        assert_eq!(count, wanted, "{name}: its subtitles");
        std::thread::sleep(Duration::from_millis(300));
        let mut sent = Vec::new();
        for _ in 0..40 {
            direction.engine_has(mpv.subtitle_layout());
            direction.update(
                generation,
                ShownSubtitle::among(&mpv.observed_tracks()),
                |it| {
                    sent.push(it);
                    mpv.set_subtitle_layout(it).map_err(|it| it.to_string())
                },
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // The lines first: they are what the viewer loses.
        let picture = picture(&mpv);
        if let Err(error) = &picture {
            eprintln!("this libmpv takes no picture without a window: {error}");
        }
        let picture = picture.ok().filter(|_| name != "Bare.y4m");
        if let Some(picture) = picture {
            lines_are_there(&picture, layout == KeepAuthored, name);
        }
        assert_eq!(as_it_loaded, layout, "{name}, as it loaded");
        assert_eq!(sent, [], "{name}, while it plays");
    }
}

/// #1809: a film with a Russian text that it marks as its default, and an English ASS that it does
/// not. The default comes on, or the language that the viewer has chosen, and its layout was there
/// before. Two alike in a row are two episodes. An English text in `Subs` is only offered, and comes
/// on for want of a better one.
#[test]
fn the_languages_that_libmpv_asks_for_are_known_before_it_chooses() {
    use okp_mpv::SubtitleLayout::{FollowText, KeepAuthored};
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-layout-languages");
    let both: &[u8] = include_bytes!("fixtures/both-inside.mkv");
    let styled: &[u8] = include_bytes!("fixtures/ass-inside-eng.mkv");
    let unnamed: &[u8] = include_bytes!("fixtures/ass-inside.mkv");
    fs::create_dir(root.path().join("Subs")).unwrap();
    let films = [
        ("Both1.mkv", both, None, Some("subrip")),
        ("Both2.mkv", both, None, Some("subrip")),
        ("Offered1.mkv", styled, Some("en,eng"), Some("ass")),
        ("Offered2.mkv", styled, Some("en,eng"), Some("ass")),
        // The film names no language: the text that was asked for comes on.
        ("Offered3.mkv", unnamed, Some("en,eng"), Some("subrip")),
        ("Russian.mkv", both, Some("ru,rus"), Some("subrip")),
        ("English.mkv", both, Some("en,eng"), Some("ass")),
    ];
    let options =
        [("vo", "null"), ("ao", "null")].map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    if !mpv.offers_subtitle_text_direction() {
        return;
    }
    mpv.start_event_pump_without_audio_devices();
    for (name, bytes, languages, codec) in films {
        fs::write(root.path().join(name), bytes).unwrap();
        if name.starts_with("Offered") {
            let text = "1\n00:00:00,000 --> 00:01:00,000\nOffered\nBeside\n";
            let file = name.replace(".mkv", ".eng.srt");
            fs::write(root.path().join("Subs").join(file), text).unwrap();
        }
        if let Some(languages) = languages {
            mpv.set_subtitle_language_preference(languages).unwrap();
        }
        mpv.load_file(&root.path().join(name)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !mpv
            .take_lifecycle_events()
            .iter()
            .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        {
            assert!(Instant::now() < deadline, "{name} did not open");
            std::thread::sleep(Duration::from_millis(5));
        }
        let layout = mpv.subtitle_layout();
        let tracks = mpv.observed_tracks();
        let mut tracks = tracks.iter();
        let on = tracks.find(|it| it.kind == okp_mpv::TrackKind::Subtitle && it.selected);
        let on = on.and_then(|it| it.codec.as_deref()).expect("a subtitle");
        println!("{name}: {on}, {layout:?}");
        if let Some(codec) = codec {
            assert_eq!(on, codec, "{name}");
        }
        let fits = if on == "ass" {
            KeepAuthored
        } else {
            FollowText
        };
        assert_eq!(layout, fits, "{name}: {on} came on");
        std::thread::sleep(Duration::from_millis(300));
        if let Ok(picture) = picture(&mpv) {
            lines_are_there(&picture, on == "ass", name);
        }
    }
}

/// #1809: the film turns its text on, and History gives it back the ASS as the second subtitle. The
/// layout for both is there before the first comes on: with the libmpv 0.36 of the Mac app the text
/// lost the lines that begin with the film when it changed for the second.
#[test]
fn both_subtitles_that_a_film_gets_back_have_all_their_lines() {
    use okp_mpv::SubtitleLayout::KeepAuthored;
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-layout-both");
    let both: &[u8] = include_bytes!("fixtures/both-inside.mkv");
    let options =
        [("vo", "null"), ("ao", "null")].map(|(name, value)| (name.to_owned(), value.to_owned()));
    for (generation, turned) in [(1, false), (2, true)] {
        // An engine of its own: the player resets the tracks for each file, and this one would go on
        // with those of the film before.
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        if !mpv.offers_subtitle_text_direction() {
            return;
        }
        mpv.start_event_pump_without_audio_devices();
        let set = |layout| mpv.set_subtitle_layout(layout).map_err(|it| it.to_string());
        let name = if turned { "Turned.mkv" } else { "Film.mkv" };
        let path = root.path().join(name);
        fs::write(&path, both).unwrap();
        // The numbers of the text and of the ASS, as History would have them.
        let numbers = |tracks: &[okp_mpv::Track]| {
            ["subrip", "ass"].map(|codec| {
                let mut tracks = tracks.iter();
                let track = tracks.find(|it| it.codec.as_deref() == Some(codec));
                track.expect("both are inside").id
            })
        };
        let wanted = move |[text, styled]: [i64; 2]| {
            if turned {
                [styled, text]
            } else {
                [text, styled]
            }
        };
        mpv.expect_subtitles(Some(Box::new(move |tracks| {
            wanted(numbers(tracks)).map(|id| Some(Some(id)))
        })));
        mpv.load_file(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !mpv
            .take_lifecycle_events()
            .iter()
            .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))
        {
            assert!(Instant::now() < deadline, "{name} did not open");
            std::thread::sleep(Duration::from_millis(5));
        }
        let as_it_loaded = mpv.subtitle_layout();
        // As late as a session may look: the first lines are on the screen.
        std::thread::sleep(Duration::from_millis(300));
        let tracks = mpv.observed_tracks();
        let ids = wanted(numbers(&tracks));
        let mut direction = TextDirection::new(Arc::new(|| {}));
        direction.engine_has(mpv.subtitle_layout());
        let choices = ids.map(|id| {
            let codec = tracks.iter().find(|it| it.id == id && it.codec.is_some());
            let codec = codec.and_then(|it| it.codec.clone());
            Some(Choice::Track { id, codec })
        });
        direction.before_both(generation, choices, set);
        mpv.select_subtitle(Some(ids[0])).unwrap();
        mpv.select_secondary_subtitle(Some(ids[1])).unwrap();
        for _ in 0..60 {
            direction.engine_has(mpv.subtitle_layout());
            direction.update(
                generation,
                ShownSubtitle::among(&mpv.observed_tracks()),
                set,
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        match picture(&mpv) {
            Ok(picture) => {
                // The second one is drawn at the top, as plain text whatever it is.
                let half = picture.len() / 2;
                let lines = |part: &[u8]| {
                    let bright = |pixel: &[u8; 3]| pixel.iter().any(|value| *value > 170);
                    let rows = part.chunks(WIDTH * 3);
                    let rows = rows.map(|row| row.as_chunks::<3>().0.iter().any(bright));
                    let rows: Vec<_> = rows.collect();
                    let begins = rows.windows(2).filter(|it| !it[0] && it[1]).count();
                    begins + usize::from(rows[0])
                };
                let (top, bottom) = (lines(&picture[..half]), lines(&picture[half..]));
                println!("{name}: {top} lines at the top, {bottom} below");
                if turned {
                    // The second one can cover the blue line at the top.
                    let lines = [2, 1].map(|colour| place(&picture, colour));
                    assert!(lines.iter().all(Option::is_some), "{name}: {lines:?}");
                    let white = |pixel: &[u8; 3]| pixel.iter().all(|value| *value > 170);
                    let above = picture[..half].as_chunks::<3>().0;
                    assert!(above.iter().any(white), "{name}: the text at the top");
                } else {
                    assert!(bottom >= 2, "{name}: {bottom} lines of the text");
                }
                assert!(top >= 2, "{name}: {top} lines of the second one");
            }
            Err(error) => eprintln!("this libmpv takes no picture without a window: {error}"),
        }
        assert_eq!(as_it_loaded, KeepAuthored, "{name}, as it loaded");
    }
}

/// #1809: the film plays with its text, and the viewer adds the ASS as the second one, or the other
/// way round. The one that is on the screen keeps the lines that have begun: with the libmpv 0.36 of
/// the Mac app the text lost them when the layout changed for the ASS.
#[test]
fn a_subtitle_keeps_its_lines_when_the_viewer_adds_another() {
    use okp_mpv::{StayingSubtitle, SubtitleLayout::FollowText};
    let _engine = engine_lock();
    let root = unique_temp_dir("okp-session-layout-added");
    let path = root.path().join("Film.mkv");
    fs::write(&path, include_bytes!("fixtures/both-inside.mkv")).unwrap();
    let options =
        [("vo", "null"), ("ao", "null")].map(|(name, value)| (name.to_owned(), value.to_owned()));
    for paused in [false, true] {
        let mut mpv = Mpv::new_with_options("no", &options).unwrap();
        if !mpv.offers_subtitle_text_direction() {
            return;
        }
        mpv.start_event_pump_without_audio_devices();
        mpv.load_file(&path).unwrap();
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "never: {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let number = |codec: &str| {
            let tracks = mpv.observed_tracks();
            let track = tracks.iter().find(|it| it.codec.as_deref() == Some(codec));
            track.map(|it| it.id)
        };
        until("both are there", &|| {
            number("subrip").is_some() && number("ass").is_some()
        });
        let (text, styled) = (number("subrip").unwrap(), number("ass").unwrap());
        until("the text is on", &|| {
            let tracks = mpv.observed_tracks();
            tracks.iter().any(|it| it.id == text && it.selected)
        });
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(mpv.subtitle_layout(), FollowText);
        let pause = |on: bool| {
            let value = if on { "yes" } else { "no" };
            mpv.command_async_with_userdata(&["set", "pause", value], 0)
        };
        pause(paused).unwrap();
        let mut direction = TextDirection::new(Arc::new(|| {}));
        direction.engine_has(mpv.subtitle_layout());
        let codec = Some("ass".to_owned());
        let choice = Choice::Track { id: styled, codec };
        direction.before(1, Some(choice), true, |layout| {
            let staying = StayingSubtitle::First(text);
            let set = mpv.set_subtitle_layout_beside(layout, staying);
            set.map_err(|it| it.to_string())
        });
        mpv.select_secondary_subtitle(Some(styled)).unwrap();
        // In a pause the lines come when the film plays on.
        pause(false).unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        until("the text is still on", &|| {
            let tracks = mpv.observed_tracks();
            let on = |id| tracks.iter().any(|it| it.id == id && it.selected);
            on(text) && on(styled) && mpv.observed_secondary_subtitle_id() == Some(styled)
        });
        match picture(&mpv) {
            Ok(picture) => {
                let below = &picture[picture.len() / 2..];
                lines_are_there(below, false, "the text");
                let above = &picture[..picture.len() / 2];
                let bright = above
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .any(|it| it.iter().any(|v| *v > 170));
                assert!(bright, "the ASS, paused {paused}");
            }
            Err(error) => eprintln!("this libmpv takes no picture without a window: {error}"),
        }
    }
}

/// The three lines of SCRIPT, or two lines of white text.
fn lines_are_there(picture: &[u8], styled: bool, name: &str) {
    if styled {
        let lines = [2, 0, 1].map(|colour| place(picture, colour));
        assert!(lines.iter().all(Option::is_some), "{name}: {lines:?}");
    } else {
        let white = |pixel: &&[u8; 3]| pixel.iter().all(|value| *value > 170);
        let rows = picture.chunks(WIDTH * 3);
        let rows = rows.map(|row| row.as_chunks::<3>().0.iter().any(|it| white(&it)));
        let rows: Vec<_> = rows.collect();
        let lines = rows.windows(2).filter(|it| !it[0] && it[1]).count();
        assert!(lines >= 2, "{name}: {lines} lines");
    }
}
