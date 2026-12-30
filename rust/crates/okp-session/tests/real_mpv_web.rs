//! #1762: a plain web address whose server goes away in the middle, with a real headless libmpv and
//! a loopback server.
mod common;

use common::{engine_lock, headless_config, wait_for};
use okp_session::Session;
use okp_session::playlist::{PlaylistAction, RepeatMode};
use okp_session::protocol::{
    Command, EndReason, Event, MediaSource, Query, QueryResult, SeekMode, SeekPrecision, Status,
};
use okp_session::repeat_round::WEB_BROKE_OFF;
use okp_test_fixtures::unique_temp_dir;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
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
    body: Vec<u8>,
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
}

#[derive(Default)]
struct Host {
    pages: Vec<Page>,
    opened: Vec<(usize, Instant)>,
    /// Those of the engine, which always names where it begins. On a machine with yt-dlp the player asks
    /// for the same pages with that too, for the copies that it keeps, and names nothing.
    played: Vec<usize>,
}

struct Web {
    session: Session,
    host: Arc<Mutex<Host>>,
    sources: Vec<MediaSource>,
    failures: Vec<String>,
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
        host.pages[number].clone()
    };
    if let Some(to) = page.to {
        return write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    let size = page.body.len() + page.lie;
    let ranges = !page.gzip && !page.chunked && page.lie == 0;
    let from = range.filter(|_| ranges).unwrap_or(0);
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
    stream.write_all(&page.body[from..end])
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
        let session = Session::new(&headless_config(dir.path())).unwrap();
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
                if let Event::Error { message, .. } = event {
                    self.failures.push(message);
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
        body: wav(seconds),
        ..Page::default()
    }
}

fn breaks_at(seconds: usize, at: usize) -> Page {
    Page {
        wall: Some(44 + at * SECOND),
        ..whole(seconds)
    }
}

/// `page` with a title in the file, which is not the name in its address.
fn titled(mut page: Page, title: &str) -> Page {
    let mut text = title.as_bytes().to_vec();
    text.resize(title.len().next_multiple_of(2).max(title.len() + 1), 0);
    text.resize(text.len().next_multiple_of(2), 0);
    let size = |bytes: usize| u32::try_from(bytes).unwrap().to_le_bytes();
    let mut tag = b"LIST".to_vec();
    tag.extend(size(4 + 8 + text.len()));
    tag.extend(b"INFOINAM");
    tag.extend(size(text.len()));
    tag.extend(text);
    page.wall = page.wall.map(|at| at + tag.len());
    page.body.splice(36..36, tag);
    let whole = page.body.len() - 8;
    page.body[4..8].copy_from_slice(&size(whole));
    page
}

/// #1833: the card of a broken address, and its row, have the title that it played with.
#[test]
fn an_address_that_breaks_off_keeps_its_title() {
    let _lock = engine_lock();
    let first = titled(breaks_at(200, 60), "The Long One");
    let mut web = Web::plays(vec![first, whole(3)], RepeatMode::Off);
    let title = |web: &Web| web.session.snapshot().title;
    web.seek(57.0);
    web.until("it plays", |web| web.at() > 57.4);
    assert_eq!(title(&web).as_deref(), Some("The Long One"));
    web.until("a card", |web| {
        assert_eq!(title(web).as_deref(), Some("The Long One"));
        !web.failures.is_empty() && web.ended()
    });
    // The player has unloaded it by now.
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(title(&web).as_deref(), Some("The Long One"));
    }
    let QueryResult::QueueView { view } = web.session.query(&Query::QueueView {}) else {
        panic!("no queue view");
    };
    assert_eq!(view.rows[0].title, "The Long One");
    // The next one does not take the name over.
    let action = PlaylistAction::Jump { index: 1 };
    web.session.dispatch(&Command::Playlist { action });
    web.until("the next one", |web| web.row() == 1);
    assert_ne!(title(&web).as_deref(), Some("The Long One"));
}

/// The title of the window, and the one of the first row in Up Next.
fn names(session: &Session) -> (Option<String>, String) {
    let QueryResult::QueueView { view } = session.query(&Query::QueueView {}) else {
        panic!("no queue view");
    };
    (session.snapshot().title, view.rows[0].title.clone())
}

/// #1833: without a title in the file the name comes from the address, and it stays as well.
#[test]
fn an_address_without_a_title_that_breaks_off_keeps_its_name() {
    let _lock = engine_lock();
    let mut web = Web::plays(vec![breaks_at(200, 60)], RepeatMode::Off);
    web.seek(57.0);
    web.until("it plays", |web| web.at() > 57.4);
    let playing = names(&web.session);
    assert!(playing.1.starts_with('0'), "{playing:?}");
    web.until("a card", |web| {
        assert_eq!(names(&web.session), playing);
        !web.failures.is_empty() && web.ended()
    });
    // The player has unloaded it by now.
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(names(&web.session), playing);
    }
}

/// #1833: a file on the disk that played to its end has the names that it played with.
#[test]
fn a_file_that_played_to_its_end_keeps_its_name() {
    let _lock = engine_lock();
    for (page, name) in [
        (titled(whole(3), "The Short One"), "The Short One"),
        (whole(3), "plain"),
    ] {
        let mut web = Web::plays(vec![whole(30)], RepeatMode::Off);
        let file = web.dir.path().join("plain.wav");
        std::fs::write(&file, page.body).unwrap();
        web.sources = vec![MediaSource::local(&file)];
        let action = PlaylistAction::Open {
            sources: web.sources.clone(),
            subtitles: Default::default(),
        };
        web.session.dispatch(&Command::Playlist { action });
        web.session.dispatch(&Command::SetPaused { paused: false });
        web.until("it plays", |web| {
            let source = web.session.snapshot().source;
            source.as_ref() == Some(&web.sources[0]) && web.at() > 0.5
        });
        let playing = names(&web.session);
        assert!(playing.1.starts_with(name), "{playing:?}");
        web.until("the end", |web| {
            assert_eq!(names(&web.session), playing);
            web.ended()
        });
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(20));
            assert_eq!(names(&web.session), playing);
        }
        assert_eq!(web.failures, [] as [&str; 0]);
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

/// A server that is back in time costs nothing, and what is whole is an end, whatever way it came.
#[test]
fn a_whole_address_ends_and_the_next_one_follows_at_once() {
    let _lock = engine_lock();
    let packed = Page {
        body: gzip(&wav(4)),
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
        body: with_header(&mp3(&[(128, 250)]), 250),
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
            body: mp3(&parts),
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
        body: mp3(&[(64, 84), (192, 250)]),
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
        body,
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

/// What was seen of one address says nothing of the next. That one names no size, so nothing of it
/// would take the place of what is left over, and its header names more than it has.
#[test]
fn a_break_is_not_told_of_the_address_after_it() {
    let _lock = engine_lock();
    let next = Page {
        body: wav(60)[..44 + 4 * SECOND].to_vec(),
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
