//! #1762: a plain web address whose server goes away in the middle, with a real headless libmpv and
//! a loopback server.
mod common;

use common::{engine_lock, headless_config, wait_for};
use okp_session::Session;
use okp_session::history::HistoryAction;
use okp_session::playlist::{PlaylistAction, RepeatMode};
use okp_session::protocol::{
    Command, EndReason, Event, MediaSource, SeekMode, SeekPrecision, SnapshotChange, Status,
};
use okp_session::repeat_round::{WEB_BROKE_OFF, WEB_STOPPED, is_break};
use okp_session::seek_details::SeekDetailsAction;
use okp_test_fixtures::unique_temp_dir;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const SECOND: usize = 8_000 * 2;

fn wav(seconds: usize) -> Vec<u8> {
    let data = (seconds * SECOND) as u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(8_000u32.to_le_bytes());
    out.extend((SECOND as u32).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(44 + data as usize, 0);
    out
}

/// Silent MP3 frames, `parts` of them at each bitrate, and nothing that tells their number. The length
/// can only be guessed.
fn mp3(parts: &[(u8, usize)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(rate, frames) in parts {
        // MPEG 1 layer III, 48 kHz.
        let (kbit, index) = match rate {
            64 => (64, 5),
            192 => (192, 11),
            _ => (128, 9),
        };
        for _ in 0..frames {
            let start = out.len();
            out.extend([0xff, 0xfb, index << 4 | 0x04, 0x64]);
            out.resize(start + 144 * kbit * 1000 / 48_000, 0);
        }
    }
    out
}

/// The header that an encoder puts before its song: how many frames and bytes there are.
fn with_header(song: &[u8], frames: u32) -> Vec<u8> {
    let mut out = song[..384].to_vec();
    out[36..40].copy_from_slice(b"Xing");
    out[40..44].copy_from_slice(&3u32.to_be_bytes());
    out[44..48].copy_from_slice(&frames.to_be_bytes());
    out[48..52].copy_from_slice(&(song.len() as u32 + 384).to_be_bytes());
    out.extend(song);
    out
}

#[derive(Clone, Default)]
struct Page {
    // Each HTTP range needs its own copy of the page settings, but shares the media bytes.
    body: Arc<[u8]>,
    /// Nothing comes from this byte on, however often it is asked for.
    wall: Option<usize>,
    /// The server is back after it was asked once for what lies behind.
    once: bool,
    /// The server names a size that is larger by so much, and knows no ranges.
    lie: usize,
    /// It names no size.
    chunked: bool,
    gzip: bool,
    to: Option<String>,
    /// The server sends a minute at first and no more, and takes so long for anything behind it.
    slow: Duration,
    /// A connection gives so many bytes at once, and the rest little by little.
    stalls: Option<usize>,
    /// What a new connection gets: this answer, or none at all when it is empty.
    refuses: Option<&'static str>,
    /// A request for this byte or a later one is not found. A connection that began before it goes on.
    refuses_from: Option<usize>,
    /// The first attempt to resume at or beyond the wall gets HTTP 503.
    unavailable_once: bool,
}

#[derive(Default)]
struct Host {
    pages: Vec<Page>,
    opened: Vec<(usize, Instant)>,
    /// Those of the engine, which always names where it begins. On a machine with yt-dlp the player asks
    /// for the same pages with that too, for the copies that it keeps, and names nothing.
    played: Vec<usize>,
    unavailable: Vec<usize>,
    resumed: Vec<usize>,
}

struct Web {
    session: Session,
    host: Arc<Mutex<Host>>,
    sources: Vec<MediaSource>,
    failures: Vec<String>,
    completed: Vec<MediaSource>,
    /// What a shell was told since the last clear: each status, and the furthest place.
    statuses: Vec<Status>,
    furthest: f64,
    dir: tempfile::TempDir,
}

fn answer(mut stream: std::net::TcpStream, host: &Mutex<Host>) -> std::io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    input.read_line(&mut line)?;
    let mut range = None;
    for header in input.by_ref().lines() {
        let header = header?.to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(from) = header
            .strip_prefix("range: bytes=")
            .and_then(|value| value.split_once('-'))
        {
            range = Some(from.0.parse::<usize>().unwrap());
        }
    }
    let number = line.split('/').nth(1).unwrap();
    let number = number.split(['.', ' ']).next().unwrap().parse::<usize>();
    let number = number.unwrap();
    let page = {
        let mut host = host.lock().unwrap();
        host.opened.push((number, Instant::now()));
        if range.is_some() {
            host.played.push(number);
        }
        let page = host.pages[number].clone();
        if let Some(from) = range {
            if page.unavailable_once && page.wall.is_some_and(|wall| from >= wall) {
                host.pages[number].wall = None;
                host.pages[number].unavailable_once = false;
                host.unavailable.push(from);
                return write!(
                    stream,
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
            if host.unavailable.contains(&from) && number == 0 {
                host.resumed.push(from);
            }
        }
        page
    };
    if let Some(answer) = page.refuses {
        if answer.is_empty() {
            return Ok(());
        }
        return write!(
            stream,
            "HTTP/1.1 {answer}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    if let Some(to) = page.to {
        return write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    let size = page.body.len() + page.lie;
    let ranges = !page.gzip && !page.chunked && page.lie == 0;
    let from = range.filter(|_| ranges).unwrap_or(0);
    if page.refuses_from.is_some_and(|first| from >= first) {
        return write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    if page.wall.is_some_and(|wall| from >= wall) {
        if page.once {
            host.lock().unwrap().pages[number].wall = None;
        }
        return Ok(());
    }
    if from > 0 {
        std::thread::sleep(page.slow);
    }
    if from >= page.body.len() {
        return write!(
            stream,
            "HTTP/1.1 416 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    let mut head = if from > 0 || range.is_some() && ranges {
        format!(
            "HTTP/1.1 206 Partial\r\nContent-Range: bytes {from}-{}/{size}\r\n",
            size - 1
        )
    } else {
        "HTTP/1.1 200 OK\r\n".to_owned()
    };
    if page.gzip {
        head += "Content-Encoding: gzip\r\n";
    }
    if !page.chunked {
        head += &format!("Content-Length: {}\r\n", size - from);
    }
    if ranges {
        head += "Accept-Ranges: bytes\r\n";
    }
    write!(
        stream,
        "{head}Content-Type: audio/x-any\r\nConnection: close\r\n\r\n"
    )?;
    let end = page.wall.unwrap_or(usize::MAX).clamp(from, page.body.len());
    if from == 0 && !page.slow.is_zero() {
        stream.write_all(&page.body[..end.min(60 * SECOND)])?;
        // Until the player hangs up.
        return stream.read(&mut [0]).map(drop);
    }
    if let Some(stalls) = page.stalls {
        let (now, later) = page.body[from..end].split_at(stalls.min(end - from));
        stream.write_all(now)?;
        for part in later.chunks(4096) {
            std::thread::sleep(Duration::from_millis(50));
            stream.write_all(part)?; // until the player hangs up
        }
        return Ok(());
    }
    stream.write_all(&page.body[from..end])
}

/// What ffmpeg makes of `options`, in a file called `name`.
fn made(name: &str, options: &[&str]) -> Vec<u8> {
    let dir = unique_temp_dir("okp-web-made");
    let file = dir.path().join(name);
    let status = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error"])
        .args(options)
        .arg(&file)
        .status()
        .expect("ffmpeg is required");
    assert!(status.success(), "{options:?}");
    std::fs::read(file).unwrap()
}

const SOUND: &str = "sine=frequency=330:sample_rate=48000:duration=900";

/// 900 seconds of sound in an MP4 file, with its index in front.
fn mp4() -> Arc<[u8]> {
    static FILM: OnceLock<Arc<[u8]>> = OnceLock::new();
    Arc::clone(FILM.get_or_init(|| {
        made(
            "film.mp4",
            &[
                "-f",
                "lavfi",
                "-i",
                SOUND,
                "-c:a",
                "aac",
                "-b:a",
                "96k",
                "-movflags",
                "+faststart",
            ],
        )
        .into()
    }))
}

/// `body` in blocks that are only stored, as a gzip file.
fn gzip(body: &[u8]) -> Vec<u8> {
    let mut crc = u32::MAX;
    for byte in body {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    let mut blocks = body.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none()));
        out.extend((block.len() as u16).to_le_bytes());
        out.extend((!(block.len() as u16)).to_le_bytes());
        out.extend(block);
    }
    out.extend((!crc).to_le_bytes());
    out.extend((body.len() as u32).to_le_bytes());
    out
}

impl Web {
    /// These pages in Up Next, and the first one plays.
    fn plays(pages: Vec<Page>, mode: RepeatMode) -> Self {
        Self::plays_with_options(pages, mode, &[])
    }

    fn plays_with_options(pages: Vec<Page>, mode: RepeatMode, options: &[(&str, &str)]) -> Self {
        let dir = unique_temp_dir("okp-web");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = pages.len();
        let host = Arc::new(Mutex::new(Host {
            pages: pages
                .into_iter()
                .map(|mut page| {
                    // The same server under another name.
                    page.to = page.to.map(|to| format!("http://localhost:{port}/{to}"));
                    page
                })
                .collect(),
            ..Host::default()
        }));
        let me = Arc::clone(&host);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, me) = (stream.unwrap(), Arc::clone(&me));
                // The player can hang up at any time.
                std::thread::spawn(move || drop(answer(stream, &me)));
            }
        });
        let sources: Vec<_> = (0..count)
            // A name that is known to be media: anything else is looked up as a page first.
            .map(|n| MediaSource::url(format!("http://127.0.0.1:{port}/{n}.wav")))
            .collect();
        let mut config = headless_config(dir.path());
        config
            .mpv_options
            .extend(
                options
                    .iter()
                    .map(|&(name, value)| okp_session::protocol::MpvOption {
                        name: name.into(),
                        value: value.into(),
                    }),
            );
        let session = Session::new(&config).unwrap();
        for action in [
            PlaylistAction::Open {
                sources: sources.clone(),
                subtitles: Default::default(),
            },
            PlaylistAction::SetRepeat { mode },
        ] {
            session.dispatch(&Command::Playlist { action });
        }
        assert!(
            wait_for(|| session.snapshot().status == Status::Paused),
            "{:?}",
            session.snapshot()
        );
        session.dispatch(&Command::SetPaused { paused: false });
        Self {
            session,
            host,
            sources,
            failures: Vec::new(),
            completed: Vec::new(),
            statuses: Vec::new(),
            furthest: 0.0,
            dir,
        }
    }

    fn seek(&self, seconds: f64) {
        self.session.dispatch(&Command::Seek {
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
            seconds,
        });
    }

    fn row(&self) -> usize {
        let source = self.session.snapshot().source.unwrap();
        self.sources.iter().position(|it| *it == source).unwrap()
    }

    fn at(&self) -> f64 {
        self.session.snapshot().time_pos.unwrap_or(0.0)
    }

    fn until(&mut self, what: &str, reached: impl Fn(&Self) -> bool) {
        let since = Instant::now();
        loop {
            for event in self.session.drain_events() {
                match event {
                    Event::Error { message, .. } => self.failures.push(message),
                    Event::FilmEnded { source, .. } => self.completed.push(source),
                    Event::SnapshotChanged { changes } => {
                        for change in changes {
                            match change {
                                SnapshotChange::Status { value } => self.statuses.push(value),
                                SnapshotChange::TimePos { value } => {
                                    self.furthest = self.furthest.max(value.unwrap_or(0.0));
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            if reached(self) {
                return;
            }
            let shown = self.session.snapshot();
            assert!(
                since.elapsed() < Duration::from_secs(40),
                "{what}: {:?} {:?} {:?}",
                shown.status,
                shown.time_pos,
                self.failures
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The pages that the engine has asked the server for so far.
    fn asked(&self) -> Vec<usize> {
        self.host.lock().unwrap().played.clone()
    }

    fn ended(&self) -> bool {
        self.session.snapshot().status == Status::Ended
    }

    /// What History has of the row: whether it was watched, and its place.
    fn history(&self, row: usize) -> Option<(bool, f64)> {
        let file: PathBuf = ["data", "history.json"].iter().collect();
        let text = std::fs::read_to_string(self.dir.path().join(file)).ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).ok()?;
        fn find<'a>(json: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
            let map = json.as_object()?;
            let mut inside = map.values();
            map.get(key)
                .or_else(|| inside.find_map(|value| find(value, key)))
        }
        let entry = find(&json, &self.sources[row].location)?;
        let finished = entry["finished"].as_bool().unwrap_or(false);
        Some((finished, entry["position"].as_f64().unwrap_or(0.0)))
    }
}

fn whole(seconds: usize) -> Page {
    Page {
        body: wav(seconds).into(),
        ..Page::default()
    }
}

fn breaks_at(seconds: usize, at: usize) -> Page {
    Page {
        wall: Some(44 + at * SECOND),
        ..whole(seconds)
    }
}

#[test]
fn an_address_that_breaks_off_says_so_and_goes_on_there() {
    let _lock = engine_lock();
    for (mode, past) in [
        (RepeatMode::Off, false),
        (RepeatMode::One, false),
        (RepeatMode::All, true),
    ] {
        let mut web = Web::plays(vec![breaks_at(200, 60), whole(3)], mode);
        web.seek(57.0);
        web.until("it plays", |web| web.at() > 57.4);
        if past {
            web.seek(150.0);
        }
        web.until("a card", |web| !web.failures.is_empty());
        std::thread::sleep(Duration::from_millis(500));
        web.until("nothing more", |_| true);
        assert_eq!(web.failures, [WEB_BROKE_OFF], "{mode:?}");
        assert_eq!(web.row(), 0, "{mode:?}");
        assert!(web.ended());
        let reason = web.session.snapshot().end_reason;
        assert_eq!(reason, Some(EndReason::Error));
        assert!(wait_for(|| web.history(0).is_some_and(|(_, at)| at > 56.0)));
        let (watched, place) = web.history(0).unwrap();
        assert!(!watched && place < 61.0, "{mode:?}: {watched} {place}");
        // The server is back, and Retry goes on there.
        web.host.lock().unwrap().pages[0].wall = None;
        web.failures.clear();
        let action = PlaylistAction::Jump { index: 0 };
        web.session.dispatch(&Command::Playlist { action });
        web.until("it goes on", |web| {
            web.session.snapshot().status == Status::Playing && web.at() > place - 1.5
        });
        assert!(
            web.at() < place + 3.0,
            "{mode:?}: {}, not {place}",
            web.at()
        );
        assert_eq!(web.failures, [] as [&str; 0]);
    }
}

/// Pause was pressed while the address opened. That press is over when Play is pressed: the connection
/// that is lost later has its card, and Retry plays on from the place that the viewer sought.
#[test]
fn a_pause_during_the_opening_is_over_when_the_connection_is_lost_later() {
    let _lock = engine_lock();
    let mut web = Web::plays(vec![whole(90), breaks_at(200, 60)], RepeatMode::Off);
    web.until("the first one plays", |web| web.at() > 0.3);
    let jump = || Command::Playlist {
        action: PlaylistAction::Jump { index: 1 },
    };
    web.session.dispatch(&jump());
    web.session.dispatch(&Command::SetPaused { paused: true });
    web.until("the second one waits", |web| {
        web.row() == 1 && web.session.snapshot().status == Status::Paused
    });
    assert!(web.at() < 1.0, "{}", web.at());
    web.seek(57.0);
    web.until("the place", |web| (56.5..57.5).contains(&web.at()));
    assert_eq!(web.session.snapshot().status, Status::Paused);
    web.session.dispatch(&Command::SetPaused { paused: false });
    web.until("a card", |web| !web.failures.is_empty() && web.ended());
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert_eq!(web.row(), 1);
    web.host.lock().unwrap().pages[1].wall = None;
    web.failures.clear();
    web.session.dispatch(&jump());
    web.until("it goes on", |web| {
        web.session.snapshot().status == Status::Playing && web.at() > 55.5
    });
    assert!(web.at() < 63.5, "{}", web.at());
    assert_eq!(web.failures, [] as [&str; 0]);
}

#[test]
fn named_http_media_keeps_its_title_when_the_connection_breaks() {
    let _lock = engine_lock();
    let title = "What happened?";
    let body = made(
        "film.wav",
        &[
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=8000:cl=mono",
            "-t",
            "90",
            "-metadata",
            "title=What happened?",
            "-c:a",
            "pcm_s16le",
        ],
    );
    let broken = Page {
        body: body.into(),
        wall: Some(60 * SECOND),
        ..Page::default()
    };
    let mut web = Web::plays(vec![broken, whole(3)], RepeatMode::Off);
    web.session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    assert_eq!(web.session.snapshot().title.as_deref(), Some(title));
    web.seek(57.0);
    web.until("a card", |web| !web.failures.is_empty() && web.ended());
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert_eq!(web.session.snapshot().title.as_deref(), Some(title));
    let okp_session::protocol::QueryResult::QueueView { view } = web
        .session
        .query(&okp_session::protocol::Query::QueueView {})
    else {
        panic!("expected Up Next");
    };
    assert_eq!(view.rows[0].title, title);
    web.session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: false },
    });
    assert_eq!(web.session.snapshot().title.as_deref(), Some("0.wav"));
}

/// ffmpeg has one log in a process, and libmpv gives it to the engine that was there first. That can be
/// one that takes long to close, or one that makes a picture.
#[test]
fn a_break_is_told_beside_an_engine_that_was_there_first() {
    let _lock = engine_lock();
    let mut first = Web::plays(vec![whole(200)], RepeatMode::Off);
    let mut web = Web::plays(vec![breaks_at(200, 60), whole(3)], RepeatMode::Off);
    web.seek(57.0);
    web.until("a card", |web| !web.failures.is_empty());
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert_eq!(web.row(), 0);
    // That line is not of the first one, which comes to its end.
    first.seek(198.0);
    first.until("its end", Web::ended);
    assert_eq!(first.failures, [] as [&str; 0]);
}

/// A server that is back in time costs nothing, and what is whole is an end, whatever way it came.
#[test]
fn a_whole_address_ends_and_the_next_one_follows_at_once() {
    let _lock = engine_lock();
    let packed = Page {
        body: gzip(&wav(4)).into(),
        gzip: true,
        ..Page::default()
    };
    let elsewhere = Page {
        to: Some("0.wav".to_owned()),
        ..Page::default()
    };
    let unnamed = Page {
        chunked: true,
        ..whole(4)
    };
    let pages = vec![whole(4), packed, elsewhere, unnamed, whole(2)];
    let mut web = Web::plays(pages, RepeatMode::Off);
    for row in 1..5 {
        let mut last = (Instant::now(), 0.0);
        while web.row() < row {
            web.until("it plays on", |_| true);
            let at = web.at();
            if at > 0.0 && at != last.1 && web.row() < row {
                last = (Instant::now(), at);
            }
            assert!(last.0.elapsed() < Duration::from_secs(8), "row {row}");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Four seconds are there, and the clock stops well before the sound does.
        assert!(last.1 > 2.0, "{row}: it ended at {}", last.1);
        web.until("the next one is asked for", |web| {
            web.asked().contains(&row)
        });
    }
    web.until("the end", Web::ended);
    // Each once, and nothing again to find out whether there is more. The third one is elsewhere. How long
    // the change takes says nothing here: the sound goes on for most of a second after the clock has
    // stopped. See `a_whole_web_address_opens_the_next_one_in_the_same_look`.
    assert_eq!(web.asked(), [0, 1, 2, 0, 3, 4]);
    assert_eq!(web.failures, [] as [&str; 0]);
    for row in 0..5 {
        assert!(
            wait_for(|| web.history(row).is_some_and(|(watched, _)| watched)),
            "{row}"
        );
    }
}

/// The length of such a file is a guess, and a common one: it must end as any other.
#[test]
fn a_song_without_a_length_ends_with_or_without_a_good_guess() {
    let _lock = engine_lock();
    let with_a_header = Page {
        body: with_header(&mp3(&[(128, 250)]), 250).into(),
        ..Page::default()
    };
    let mut web = Web::plays(vec![with_a_header, whole(1)], RepeatMode::Off);
    web.until("the next one, at its end", |web| {
        web.row() == 1 && web.ended()
    });
    assert_eq!(web.failures, [] as [&str; 0]);
    for parts in [
        vec![(128, 250)],
        // The guess is far too long: 2 s at the low rate, and the rest at the high one.
        vec![(64, 84), (192, 250)],
        // And far too short.
        vec![(192, 84), (64, 250)],
    ] {
        let song = Page {
            body: mp3(&parts).into(),
            ..Page::default()
        };
        let mut web = Web::plays(vec![song, whole(1)], RepeatMode::Off);
        web.until("the next one, at its end", |web| {
            web.row() == 1 && web.ended()
        });
        assert_eq!(web.failures, [] as [&str; 0], "{parts:?}");
        assert!(wait_for(|| web
            .history(0)
            .is_some_and(|(watched, _)| watched)));
    }
}

/// The connection fails and is back at once. The guess of the length is far too long, and a failed read
/// alone must not make that a break.
#[test]
fn a_song_without_a_length_whose_connection_came_back_ends() {
    let _lock = engine_lock();
    let song = Page {
        body: mp3(&[(64, 84), (192, 250)]).into(),
        wall: Some(70_000),
        once: true,
        ..Page::default()
    };
    let mut web = Web::plays(vec![song, whole(1)], RepeatMode::Off);
    web.until("the next one, at its end", |web| {
        web.row() == 1 && web.ended()
    });
    assert_eq!(web.failures, [] as [&str; 0]);
    let opened = &web.host.lock().unwrap().opened;
    assert!(opened.iter().filter(|(page, _)| *page == 0).count() > 1);
}

/// The one card that is wrong, and known: the server names a size that its song does not have. The
/// header of the song does not fit that size, so the length is guessed from the size instead. It was
/// played to its end, and Next goes on.
#[test]
fn a_song_of_a_wrong_size_gets_a_card() {
    let _lock = engine_lock();
    let body = with_header(&mp3(&[(128, 500)]), 500);
    let song = Page {
        lie: body.len(),
        body: body.into(),
        ..Page::default()
    };
    let mut web = Web::plays(vec![song, whole(2)], RepeatMode::Off);
    web.until("it ends", Web::ended);
    web.until("nothing more", |_| true);
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert_eq!(web.row(), 0);
    // History has it, not as watched, and nowhere behind what was played.
    if let Some((watched, place)) = web.history(0) {
        assert!(!watched && place < 12.5, "{place}");
    }
    let action = PlaylistAction::Next {};
    web.session.dispatch(&Command::Playlist { action });
    web.until("the next one, at its end", |web| {
        web.row() == 1 && web.ended()
    });
    assert_eq!(web.failures.len(), 1);
}

/// Longer than two minutes ahead, and for longer than History waits between two saves: a target that
/// was never reached must not become the place, not by Pause either.
#[test]
fn history_never_gets_a_place_that_a_seek_did_not_reach() {
    let _lock = engine_lock();
    for pauses in [false, true] {
        let mut web = Web::plays(vec![breaks_at(900, 60)], RepeatMode::Off);
        web.seek(57.0);
        web.until("it plays", |web| web.at() > 57.4);
        web.seek(800.0);
        web.until("the seek waits", |web| web.at() > 700.0);
        if pauses {
            web.session.dispatch(&Command::SetPaused { paused: true });
        }
        web.until("a card", |web| !web.failures.is_empty() && web.ended());
        let kept = || web.history(0).filter(|(_, at)| (56.0..61.0).contains(at));
        assert!(
            wait_for(|| kept().is_some()),
            "{pauses}: {:?}",
            web.history(0)
        );
        // Retry goes there.
        web.host.lock().unwrap().pages[0].wall = None;
        web.failures.clear();
        let action = PlaylistAction::Jump { index: 0 };
        web.session.dispatch(&Command::Playlist { action });
        web.until("it is open again", |web| {
            let shown = web.session.snapshot();
            let open = matches!(shown.status, Status::Playing | Status::Paused);
            open && web.at() > 50.0
        });
        // The pause of the listener outlives the break.
        web.session.dispatch(&Command::SetPaused { paused: false });
        web.until("it goes on", |web| {
            web.session.snapshot().status == Status::Playing
        });
        assert!(web.at() < 70.0, "{pauses}: {}", web.at());
        // One that arrives is a place, also while it is paused.
        web.session.dispatch(&Command::SetPaused { paused: true });
        web.seek(700.0);
        web.until("it is there", |web| (web.at() - 700.0).abs() < 1.0);
        web.session.dispatch(&Command::SetPaused { paused: false });
        web.until("it plays", |web| web.at() > 700.2);
        web.session.dispatch(&Command::SetPaused { paused: true });
        assert!(wait_for(|| web
            .history(0)
            .is_some_and(|(_, at)| at > 699.0)));
    }
}

/// Close right after the seek has arrived, playing or paused.
#[test]
fn a_seek_that_arrives_is_a_place_when_the_address_is_closed_at_once() {
    let _lock = engine_lock();
    for paused in [false, true] {
        let mut web = Web::plays(vec![whole(900)], RepeatMode::Off);
        web.until("it plays", |web| web.at() > 0.3);
        web.session.dispatch(&Command::SetPaused { paused });
        web.seek(500.0);
        web.until("it is there", |web| {
            // One look: of two, the first can be from before the seek and the second from its middle.
            let shown = web.session.snapshot();
            !shown.seeking && shown.time_pos.is_some_and(|at| (at - 500.0).abs() < 1.0)
        });
        web.session.dispatch(&Command::Close {});
        let there = || {
            web.history(0)
                .is_some_and(|(_, at)| (at - 500.0).abs() < 2.0)
        };
        assert!(wait_for(there), "paused {paused}: {:?}", web.history(0));
    }
}

/// The server is there and needs a moment. Whoever leaves in that moment has seen the clock at the
/// target, and that is their place.
#[test]
fn a_seek_that_a_server_is_about_to_answer_is_a_place_on_leaving() {
    let _lock = engine_lock();
    for leaves in ["close", "next", "quit"] {
        for paused in [false, true] {
            let page = Page {
                slow: Duration::from_millis(700),
                ..whole(900)
            };
            let mut web = Web::plays(vec![page, whole(60)], RepeatMode::Off);
            web.session.set_quit_save_timeout(common::WAIT_LIMIT);
            web.until("it plays", |web| web.at() > 0.3);
            web.session.dispatch(&Command::SetPaused { paused });
            web.seek(800.0);
            web.until("the clock is there and the song is not", |web| {
                let shown = web.session.snapshot();
                shown.seeking && shown.time_pos.is_some_and(|at| (at - 800.0).abs() < 1.0)
            });
            match leaves {
                "close" => drop(web.session.dispatch(&Command::Close {})),
                "next" => {
                    let action = PlaylistAction::Next {};
                    drop(web.session.dispatch(&Command::Playlist { action }));
                }
                _ => drop(web.session.dispatch(&Command::CloseForQuit {
                    queue_incomplete: false,
                })),
            }
            let near = |at: f64| (at - 800.0).abs() < 2.0;
            let there = || web.history(0).is_some_and(|(_, at)| near(at));
            assert!(
                wait_for(there),
                "{leaves}, paused {paused}: {:?}",
                web.history(0)
            );
            if leaves == "quit" {
                web.host.lock().unwrap().pages[0].slow = Duration::ZERO;
                web.session = Session::new(&headless_config(web.dir.path())).unwrap();
                web.session.dispatch(&Command::RestoreQueue {});
                web.until("it is back", |web| {
                    web.session.snapshot().status == Status::Paused && web.at() > 1.0
                });
                assert!(near(web.at()), "paused {paused}: {}", web.at());
            }
        }
    }
}

/// #1825: the player quits when a seek has waited for a server that has gone, or right after one that
/// arrived. The next start goes on where the film was played.
#[test]
fn a_quit_keeps_the_place_that_was_played() {
    let _lock = engine_lock();
    for (arrives, paused) in [(false, false), (false, true), (true, false), (true, true)] {
        let page = if arrives {
            whole(900)
        } else {
            breaks_at(900, 60)
        };
        let mut web = Web::plays(vec![page], RepeatMode::Off);
        web.session.set_quit_save_timeout(common::WAIT_LIMIT);
        web.seek(57.0);
        web.until("it plays", |web| web.at() > 57.4);
        web.session.dispatch(&Command::SetPaused { paused });
        web.seek(800.0);
        web.until("the clock is there", |web| {
            let shown = web.session.snapshot();
            shown.time_pos.is_some_and(|at| at > 700.0) && !(arrives && shown.seeking)
        });
        if !arrives {
            // Until then the server could still answer.
            std::thread::sleep(okp_mpv::SeekUnderWay::ANSWERS_WITHIN + Duration::from_millis(100));
        }
        web.session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        web.host.lock().unwrap().pages[0].wall = None;
        web.session = Session::new(&headless_config(web.dir.path())).unwrap();
        web.session.dispatch(&Command::RestoreQueue {});
        web.until("it is back", |web| {
            web.session.snapshot().status == Status::Paused && web.at() > 1.0
        });
        let place = if arrives { 799.0..803.0 } else { 56.5..61.0 };
        let at = web.at();
        assert!(
            place.contains(&at),
            "arrives {arrives}, paused {paused}: {at}"
        );
    }
}

/// The server is gone for new connections only, and the one that is open lives on. A seek to what it has
/// not sent yet then ends an MP4 at once, and libmpv logs no lost connection.
#[test]
fn a_seek_to_a_server_that_is_gone_is_no_end() {
    let film = Page {
        body: mp4(),
        stalls: Some(2 * 1024 * 1024),
        ..Page::default()
    };
    let _lock = engine_lock();
    for refuses in ["", "404 Not Found", "503 Busy"] {
        let mut web = Web::plays(vec![film.clone(), whole(3)], RepeatMode::Off);
        web.seek(20.0);
        web.until("it plays", |web| web.at() > 20.4);
        web.host.lock().unwrap().pages[0].refuses = Some(refuses);
        web.seek(700.0);
        web.until("a card", |web| {
            assert_eq!(web.row(), 0, "{refuses:?}: the next row plays");
            !web.failures.is_empty() && web.ended()
        });
        // A libmpv that logs the refusal knows more.
        assert!(
            is_break(&web.failures[0]),
            "{refuses:?}: {:?}",
            web.failures
        );
        // Nobody asks the server again by itself.
        let asked = web.host.lock().unwrap().opened.len();
        std::thread::sleep(Duration::from_millis(1500));
        web.until("nothing more", |_| true);
        assert_eq!(web.failures.len(), 1, "{refuses:?}: {:?}", web.failures);
        assert_eq!(web.host.lock().unwrap().opened.len(), asked, "{refuses:?}");
        let kept = || web.history(0);
        assert!(
            wait_for(|| kept().is_some_and(|(_, at)| (20.0..24.0).contains(&at))),
            "{refuses:?}: {:?}",
            kept()
        );
        assert!(!kept().unwrap().0, "{refuses:?}: watched");
        // The server is back, and Retry goes on there.
        {
            let page = &mut web.host.lock().unwrap().pages[0];
            (page.refuses, page.stalls) = (None, None);
        }
        web.failures.clear();
        let action = PlaylistAction::Jump { index: 0 };
        web.session.dispatch(&Command::Playlist { action });
        web.until("it goes on", |web| {
            web.session.snapshot().status == Status::Playing && web.at() > 20.0
        });
        assert!(web.at() < 26.0, "{refuses:?}: {}", web.at());
        assert_eq!(web.failures, [] as [&str; 0]);
        // And its honest end is one.
        web.seek(899.5);
        web.until("the next row", |web| web.row() == 1);
        assert_eq!(web.failures, [] as [&str; 0]);
        assert!(wait_for(|| web
            .history(0)
            .is_some_and(|(watched, _)| watched)));
    }
}

#[test]
fn an_external_subtitle_404_preserves_honest_eof() {
    let _lock = engine_lock();
    for seek in [false, true] {
        let missing = Page {
            refuses: Some("404 Not Found"),
            ..Page::default()
        };
        let mut web = Web::plays(vec![whole(6), whole(3), missing], RepeatMode::Off);
        web.until("the film plays", |web| web.at() > 0.3);
        if seek {
            web.seek(3.0);
            web.until("the seek lands and the film plays on", |web| web.at() > 3.2);
        }
        let path = web.sources[2].location.replace(".wav", ".srt");
        web.session.dispatch(&Command::AddSubtitle { path });
        web.until("mpv requests the missing subtitle", |web| {
            web.host
                .lock()
                .unwrap()
                .opened
                .iter()
                .any(|&(page, _)| page == 2)
        });
        web.until("the film ends and the queue advances", |web| {
            web.completed.contains(&web.sources[0]) && web.row() == 1
        });
        assert!(wait_for(|| web
            .history(0)
            .is_some_and(|(watched, _)| watched)));
        assert!(!web.failures.iter().any(|message| is_break(message)));
    }
}

#[test]
fn an_http_503_followed_by_mpv_reconnect_preserves_honest_eof() {
    let _lock = engine_lock();
    let film = Page {
        wall: Some(SECOND * 4 + 44),
        unavailable_once: true,
        ..whole(8)
    };
    let mut web = Web::plays_with_options(
        vec![film, whole(3)],
        RepeatMode::Off,
        &[("stream-lavf-o", "reconnect=1,reconnect_on_http_error=503")],
    );
    web.until("the recovered film ends and the queue advances", |web| {
        web.completed.contains(&web.sources[0]) && web.row() == 1
    });
    assert!(wait_for(|| web
        .history(0)
        .is_some_and(|(watched, _)| watched)));
    assert_eq!(web.failures, [] as [&str; 0]);
    let host = web.host.lock().unwrap();
    assert_eq!(host.unavailable.len(), 1);
    assert!(host.resumed.contains(&host.unavailable[0]));
}

/// The film stands at its honest end, paused, and its last picture keeps it there. The server goes, and
/// the viewer goes back to what has not come yet. That second end is none.
#[test]
fn a_seek_back_from_a_paused_end_is_looked_at_too() {
    let film = Page {
        body: mp4_with_a_picture(),
        stalls: Some(2 * 1024 * 1024),
        ..Page::default()
    };
    let _lock = engine_lock();
    let mut web = Web::plays(vec![film, whole(3)], RepeatMode::Off);
    web.seek(20.0);
    web.until("it plays", |web| web.at() > 20.4);
    web.session.dispatch(&Command::SetPaused { paused: true });
    web.seek(899.9);
    web.until("it is at its end", |web| web.at() > 899.0);
    web.seek(905.0);
    std::thread::sleep(Duration::from_millis(1000));
    web.until("it stays there", |web| web.row() == 0 && !web.ended());
    web.host.lock().unwrap().pages[0].refuses = Some("404 Not Found");
    web.seek(500.0);
    // libmpv closes the file at once, or has its last pictures left and closes it after them.
    std::thread::sleep(Duration::from_millis(1000));
    web.until("nothing follows", |web| web.row() == 0);
    if web.failures.is_empty() {
        web.session.dispatch(&Command::SetPaused { paused: false });
    }
    web.until("a card", |web| {
        assert_eq!(web.row(), 0, "the next row plays");
        !web.failures.is_empty() && web.ended()
    });
    assert!(is_break(&web.failures[0]), "{:?}", web.failures);
    let kept = || web.history(0);
    assert!(wait_for(|| kept().is_some_and(
        |(watched, at)| !watched && (20.0..30.0).contains(&at)
    )));
}

/// The same with a picture. libmpv looks for a last one at an end, and shows its place meanwhile.
fn mp4_with_a_picture() -> Arc<[u8]> {
    static FILM: OnceLock<Arc<[u8]>> = OnceLock::new();
    Arc::clone(FILM.get_or_init(|| {
        let picture = "testsrc2=s=128x72:r=5:d=900";
        let made_of = ["-f", "lavfi", "-i", SOUND, "-f", "lavfi", "-i", picture];
        let how = ["-c:v", "mpeg4", "-g", "10", "-b:v", "60k"];
        let sound = ["-c:a", "aac", "-b:a", "64k", "-movflags", "+faststart"];
        made("film.mp4", &[&made_of[..], &how, &sound].concat()).into()
    }))
}

const GAP: usize = 32 * 1024 * 1024;

/// That film with a gap in its bytes after about so many seconds, as other tools leave one. It is too wide
/// to read over, so the demuxer asks the server for what lies behind it, and nobody has to seek. Returns
/// also where that is.
fn mp4_with_a_gap(seconds: usize) -> (Arc<[u8]>, usize) {
    let mut film = mp4_with_a_picture().to_vec();
    let number =
        |film: &[u8], at: usize| u32::from_be_bytes(film[at..at + 4].try_into().unwrap()) as usize;
    let find = |film: &[u8], name: &[u8], from: usize| {
        let mut parts = film[from..].windows(4);
        parts.position(|it| it == name).map(|at| at + from)
    };
    let data = find(&film, b"mdat", 0).unwrap();
    let mut chunks = Vec::new();
    let mut from = 0;
    while let Some(table) = find(&film[..data], b"stco", from) {
        let count = number(&film, table + 8);
        chunks.extend((0..count).map(|n| table + 12 + n * 4));
        from = table + 4;
    }
    assert!(chunks.len() > 100, "{}", chunks.len());
    let wanted = data + (film.len() - data) / 900 * seconds;
    let starts = chunks.iter().map(|at| number(&film, *at));
    let cut = starts.filter(|start| *start >= wanted).min().unwrap();
    for at in chunks {
        let start = number(&film, at);
        if start >= cut {
            film[at..at + 4].copy_from_slice(&((start + GAP) as u32).to_be_bytes());
        }
    }
    let size = number(&film, data - 4) + GAP;
    film[data - 4..data].copy_from_slice(&(size as u32).to_be_bytes());
    film.splice(cut..cut, std::iter::repeat_n(0, GAP));
    (film.into(), cut + GAP)
}

/// #2038: the server has the file no more when the film asks for its next part. Nobody has sought, and
/// ffmpeg says only what the server answered.
#[test]
fn a_film_whose_next_part_is_refused_has_not_ended() {
    let _lock = engine_lock();
    for (gap, seek) in [(12, None), (60, Some(40.0))] {
        let (body, behind) = mp4_with_a_gap(gap);
        let film = Page {
            body,
            refuses_from: Some(behind),
            ..Page::default()
        };
        let missing = Page {
            refuses: Some("404 Not Found"),
            ..Page::default()
        };
        let mut web = Web::plays(vec![film, whole(3), missing], RepeatMode::Off);
        if let Some(seek) = seek {
            web.seek(seek);
            web.until("it plays there", |web| web.at() > seek + 0.4);
        }
        web.until("a card", |web| {
            assert_eq!(web.row(), 0, "{gap}: the next row plays");
            !web.failures.is_empty() && web.ended()
        });
        assert_eq!(web.failures, [WEB_BROKE_OFF], "{gap}");
        assert_eq!(web.completed, [], "{gap}");
        let reason = web.session.snapshot().end_reason;
        assert_eq!(reason, Some(EndReason::Error), "{gap}");
        let place = web.furthest;
        assert!(
            (gap as f64 / 2.0..gap as f64 * 1.5).contains(&place),
            "{gap}: {place}"
        );
        if seek.is_some() {
            let kept = || web.history(0);
            assert!(
                wait_for(|| kept().is_some_and(|(_, at)| (place - at).abs() < 2.0)),
                "{place}: {:?}",
                kept()
            );
        }
        assert!(web.history(0).is_none_or(|(watched, _)| !watched), "{gap}");
        // The file is back, and Retry goes on there.
        web.host.lock().unwrap().pages[0].refuses_from = None;
        web.failures.clear();
        let action = PlaylistAction::Jump { index: 0 };
        web.session.dispatch(&Command::Playlist { action });
        web.until("it goes on", |web| {
            web.session.snapshot().status == Status::Playing && web.at() > 0.5
        });
        // And its honest end is one, also when the server refuses something else.
        let path = web.sources[2].location.replace(".wav", ".srt");
        web.session.dispatch(&Command::AddSubtitle { path });
        web.until("the subtitle is asked for", |web| {
            let host = web.host.lock().unwrap();
            host.opened.iter().any(|(page, _)| *page == 2)
        });
        web.seek(899.5);
        web.until("the next row", |web| web.row() == 1);
        // The subtitle has a message of its own.
        let breaks = |web: &Web| web.failures.iter().any(|message| is_break(message));
        assert!(!breaks(&web), "{gap}: {:?}", web.failures);
        assert!(wait_for(|| web
            .history(0)
            .is_some_and(|(watched, _)| watched)));
    }
}

/// The file on the server is not whole. A seek to what is not there says that it stopped, and nothing of
/// a connection, and one Retry is one try.
#[test]
fn a_seek_to_what_the_file_does_not_have_says_that_it_stopped() {
    let body = mp4();
    let half = Page {
        body: Arc::from(&body[..body.len() * 6 / 10]),
        // Otherwise all of it has come before the seek, and the end is taken for one.
        stalls: Some(2 * 1024 * 1024),
        ..Page::default()
    };
    let _lock = engine_lock();
    let mut web = Web::plays(vec![half, whole(1)], RepeatMode::Off);
    web.seek(20.0);
    web.until("it plays", |web| web.at() > 20.4);
    for _ in 0..2 {
        web.seek(800.0);
        web.until("a card", |web| !web.failures.is_empty() || web.row() == 1);
        assert_eq!(web.failures, [WEB_STOPPED]);
        web.until("its end", Web::ended);
        assert_eq!(web.row(), 0);
        let since = Instant::now();
        web.until("one card and its place saved", |web| {
            assert_eq!(web.failures, [WEB_STOPPED]);
            assert_eq!(web.row(), 0);
            since.elapsed() >= Duration::from_secs(1)
                && web
                    .history(0)
                    .is_some_and(|(watched, at)| !watched && (20.0..30.0).contains(&at))
        });
        web.failures.clear();
        let action = PlaylistAction::Jump { index: 0 };
        web.session.dispatch(&Command::Playlist { action });
        web.until("it goes on", |web| {
            web.session.snapshot().status == Status::Playing && web.at() > 20.5
        });
    }
}

/// What looks like a seek that led nowhere, and is none. All of these are whole.
#[test]
fn a_whole_address_ends_however_it_is_watched() {
    // Six pictures of a megabyte or so, one in 15 s, and no sound. The last seconds have no picture.
    let slides = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=1280x720:r=1/15:d=90,noise=alls=90:allf=t",
        "-c:v",
        "mjpeg",
        "-q:v",
        "2",
    ];
    let front = [&slides[..], &["-movflags", "+faststart"]].concat();
    let cover = [
        &["-f", "lavfi", "-i", SOUND, "-f", "lavfi", "-i"][..],
        &["testsrc2=s=64x64:r=1:d=1", "-map", "0", "-map", "1"],
        &["-frames:v", "1", "-c:v", "mjpeg", "-b:a", "128k"],
        &["-disposition:v", "attached_pic"],
    ]
    .concat();
    let page = |body: Vec<u8>| Page {
        body: body.into(),
        ..Page::default()
    };
    let pictures = page(made("slides.mp4", &front));
    assert!(pictures.body.len() > 1024 * 1024, "{}", pictures.body.len());
    let film = Page {
        body: mp4(),
        ..Page::default()
    };
    let cases: [(&str, Page, &[f64]); 8] = [
        ("the last gap of the pictures", pictures.clone(), &[82.0]),
        ("the gap before it", pictures.clone(), &[62.0]),
        (
            "with the index behind",
            page(made("slides.mp4", &slides)),
            &[82.0],
        ),
        ("in Matroska", page(made("slides.mkv", &slides)), &[82.0]),
        ("the end of the pictures", pictures.clone(), &[90.0]),
        ("behind it", pictures.clone(), &[95.0]),
        ("a cover", page(made("song.mp3", &cover)), &[894.0]),
        ("seeks in a row", film.clone(), &[700.0, 300.0, 894.0]),
    ];
    let _lock = engine_lock();
    for (what, page, seeks) in cases {
        let mut web = Web::plays(vec![page, whole(1)], RepeatMode::Off);
        // A picture that stands still has no clock that goes.
        web.until("it is open", |web| {
            web.session.snapshot().status == Status::Playing
        });
        std::thread::sleep(Duration::from_millis(300));
        seeks.iter().for_each(|to| web.seek(*to));
        web.until(what, |web| web.row() == 1 && web.ended());
        assert_eq!(web.failures, [] as [&str; 0], "{what}");
    }
    // It is paused while it seeks, and then plays on slowly.
    let mut web = Web::plays(vec![film.clone(), whole(1)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    web.session.dispatch(&Command::SetPaused { paused: true });
    web.seek(893.0);
    web.until("the paused seek arrived", |web| {
        let shown = web.session.snapshot();
        shown.status == Status::Paused
            && !shown.seeking
            && shown.time_pos.is_some_and(|at| at > 892.0)
    });
    web.session.dispatch(&Command::SetSpeed { speed: 0.25 });
    web.session.dispatch(&Command::SetPaused { paused: false });
    web.until("it plays slowly", |web| web.at() > 893.3);
    web.session.dispatch(&Command::SetSpeed { speed: 2.0 });
    web.until("the next row", |web| web.row() == 1);
    assert_eq!(web.failures, [] as [&str; 0]);
    assert!(wait_for(|| web
        .history(0)
        .is_some_and(|(watched, _)| watched)));
    // A loop from A to B near the end, and then on to it.
    drop(web); // the log of ffmpeg goes to one engine of the process
    let mut web = Web::plays(vec![film.clone(), whole(1)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    let toggle = || Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    };
    web.seek(888.0);
    web.until("A", |web| (888.1..889.0).contains(&web.at()));
    web.session.dispatch(&toggle());
    web.until("B", |web| web.at() > 891.0);
    web.session.dispatch(&toggle());
    for _ in 0..2 {
        web.until("back at A", |web| web.at() < 889.0);
        web.until("near B", |web| web.at() > 890.0);
    }
    web.session.dispatch(&toggle());
    web.until("the next row", |web| web.row() == 1);
    assert_eq!(web.failures, [] as [&str; 0]);
    // It repeats: twice through its end.
    drop(web); // the log of ffmpeg goes to one engine of the process
    let mut web = Web::plays(vec![film], RepeatMode::One);
    for _ in 0..2 {
        web.until("it plays", |web| (0.3..100.0).contains(&web.at()));
        web.seek(894.0);
        web.until("near its end", |web| web.at() > 893.0);
        web.until("its start", |web| web.at() < 100.0);
    }
    assert_eq!(web.failures, [] as [&str; 0]);
}

/// The file is held at its end for one look, and a shell is told of no pause there, nor of a place that
/// nobody has been to. A pause of the viewer keeps the last picture as before.
#[test]
fn nobody_is_told_that_the_end_was_held() {
    let film = Page {
        body: mp4_with_a_picture(),
        ..Page::default()
    };
    let _lock = engine_lock();
    let mut web = Web::plays(vec![whole(2), film.clone(), whole(2)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    web.statuses.clear();
    web.until("the film", |web| web.row() == 1 && web.at() > 0.3);
    web.seek(897.0);
    web.until("the last one, at its end", |web| {
        web.row() == 2 && web.ended()
    });
    assert!(
        !web.statuses.contains(&Status::Paused),
        "{:?}",
        web.statuses
    );
    assert_eq!(web.failures, [] as [&str; 0]);
    // The connection breaks while it plays, and the log says so.
    let broken = Page {
        wall: Some(film.body.len() / 10),
        ..film.clone()
    };
    drop(web); // the log of ffmpeg goes to one engine of the process
    let mut web = Web::plays(vec![broken, whole(2)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    web.seek(60.0);
    web.furthest = 0.0;
    web.until("a card", |web| {
        assert_eq!(web.row(), 0);
        !web.failures.is_empty() && web.ended()
    });
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert!(web.furthest < 120.0, "{}", web.furthest);
    // A seek that the server refuses.
    let film = Page {
        stalls: Some(film.body.len() / 5),
        ..film
    };
    drop(web); // the log of ffmpeg goes to one engine of the process
    let mut web = Web::plays(vec![film, whole(2)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    web.host.lock().unwrap().pages[0].refuses = Some("503 Busy");
    (web.furthest, web.statuses) = (0.0, Vec::new());
    web.seek(700.0);
    web.until("a card", |web| !web.failures.is_empty() && web.ended());
    assert!(web.furthest < 701.0, "{}", web.furthest);
    assert!(
        !web.statuses.contains(&Status::Paused),
        "{:?}",
        web.statuses
    );
}

/// The end is the same whatever the queue does then, and for a viewer who leaves in that moment.
#[test]
fn a_held_end_goes_with_a_private_session_a_shuffle_and_a_quit() {
    let _lock = engine_lock();
    let rows = 4;
    let mut web = Web::plays((0..rows).map(|_| whole(1)).collect(), RepeatMode::Off);
    for command in [
        Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        },
        Command::Playlist {
            action: PlaylistAction::SetShuffle {
                enabled: true,
                seed: Some(7),
            },
        },
    ] {
        web.session.dispatch(&command);
    }
    let seen = std::cell::RefCell::new(std::collections::BTreeSet::new());
    web.until("the last row ends", |web| {
        seen.borrow_mut().insert(web.row());
        seen.borrow().len() == rows && web.ended()
    });
    assert_eq!(web.failures, [] as [&str; 0]);
    let rest = (1..rows).filter_map(|row| web.history(row)).count();
    assert_eq!(rest, 0, "a private session is told to nobody");
    // One second of sound: some of these leave before the end is held, some at it, and some after.
    for wait in (0..12).map(|step| Duration::from_millis(300 + step * 70)) {
        drop(web); // the log of ffmpeg goes to one engine of the process
        web = Web::plays(vec![whole(1)], RepeatMode::Off);
        std::thread::sleep(wait);
        let since = Instant::now();
        web.session.dispatch(&Command::CloseForQuit {
            queue_incomplete: false,
        });
        let took = since.elapsed();
        assert!(took < Duration::from_secs(2), "{wait:?}: {took:?}");
        assert!(wait_for(
            || web.session.snapshot().status == Status::Idle || web.ended()
        ));
    }
}

/// A playlist of parts has its own ends, and is not held.
#[test]
fn a_playlist_of_parts_goes_on_to_the_next_row() {
    let part = Page {
        body: made(
            "part.ts",
            &["-f", "lavfi", "-i", SOUND, "-t", "12", "-c:a", "aac"],
        )
        .into(),
        ..Page::default()
    };
    let list = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:12\n#EXTINF:12.0,\n1.ts\n#EXT-X-ENDLIST\n";
    let list = Page {
        body: Arc::from(list.as_bytes()),
        ..Page::default()
    };
    let _lock = engine_lock();
    let mut web = Web::plays(vec![list, part, whole(1)], RepeatMode::Off);
    web.until("it plays", |web| web.at() > 0.3);
    web.seek(5.0);
    web.until("the last row, at its end", |web| {
        web.row() == 2 && web.ended()
    });
    assert_eq!(web.failures, [] as [&str; 0]);
}

/// Such a film is over when the viewer goes to its end, and the next one follows.
#[test]
fn a_seek_to_the_end_of_a_film_is_its_end() {
    let film = Page {
        body: mp4(),
        ..Page::default()
    };
    let _lock = engine_lock();
    // More than once: the file can end before anybody has seen its clock at the target.
    for to in [899.5, 900.0, 950.0].repeat(3) {
        let mut web = Web::plays(vec![film.clone(), whole(1)], RepeatMode::Off);
        web.until("it plays", |web| web.at() > 0.3);
        web.seek(to);
        web.until("the next one, at its end", |web| {
            web.row() == 1 && web.ended()
        });
        assert_eq!(web.failures, [] as [&str; 0], "{to}");
        let watched = || web.history(0).is_some_and(|(watched, _)| watched);
        assert!(wait_for(watched), "{to}: {:?}", web.history(0));
    }
}

/// What was seen of one address says nothing of the next. That one names no size, so nothing of it
/// would take the place of what is left over, and its header names more than it has.
#[test]
fn a_break_is_not_told_of_the_address_after_it() {
    let _lock = engine_lock();
    let next = Page {
        body: Arc::from(&wav(60)[..44 + 4 * SECOND]),
        chunked: true,
        ..Page::default()
    };
    let mut web = Web::plays(vec![breaks_at(200, 60), next], RepeatMode::Off);
    web.seek(57.0);
    web.until("a card", |web| !web.failures.is_empty() && web.ended());
    assert_eq!((web.row(), web.failures.len()), (0, 1));
    let action = PlaylistAction::Next {};
    web.session.dispatch(&Command::Playlist { action });
    web.until("the next one plays", |web| web.row() == 1 && web.at() > 2.0);
    web.until("its end", Web::ended);
    std::thread::sleep(Duration::from_millis(300));
    web.until("nothing more", |_| true);
    assert_eq!(web.failures, [WEB_BROKE_OFF]);
    assert_eq!(web.session.snapshot().end_reason, Some(EndReason::Eof));
}

/// With no size there is nothing to tell a break by, so it stays an end.
#[test]
fn an_address_without_a_size_ends_where_it_breaks_off() {
    let _lock = engine_lock();
    let film = Page {
        chunked: true,
        ..breaks_at(60, 9)
    };
    let mut web = Web::plays(vec![film], RepeatMode::Off);
    web.until("it ends", Web::ended);
    assert_eq!(web.failures, [] as [&str; 0]);
}
