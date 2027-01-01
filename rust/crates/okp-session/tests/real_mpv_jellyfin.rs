//! Exercise the complete authenticated Direct Play handoff on a disposable
//! loopback origin with a real headless libmpv. No Jellyfin account is needed.
mod common;

use common::{engine_lock, headless_config, tone_fixture, wait_for, write_media_fixture};
use okp_core::clip_export::{ClipExporterConfig, discover_ffmpeg};
use okp_core::jellyfin::Jellyfin;
use okp_core::seek_preview::PreviewCapability;
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, Event, HistoryQuery, HistoryQueryResult, MediaSource, Query,
    QueryResult, SeekMode, SeekPrecision, Status,
};
use okp_session::seek_details::PREVIEW_FRAME_BYTES;
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

const MOVIE: &str = "26d0a6ed629f4ef78fbe19b4c451952b";
const EDITION: &str = "c17974a682154f8289a35fd0460da330";

fn trickplay_sheet() -> Vec<u8> {
    let sheet = image::RgbImage::from_fn(320, 90, |x, _| {
        image::Rgb(if x < 160 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&sheet)
        .unwrap();
    bytes
}

fn fixture(dir: &Path) -> (Vec<u8>, &'static str) {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        write_media_fixture(dir);
        return (std::fs::read(tone_fixture(dir)).unwrap(), "wav");
    };
    let path = dir.join("direct.mp4");
    let status = std::process::Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=176x100:r=24:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=440:d=2",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=eng",
            "-c:v",
            "mpeg4",
            "-g",
            "12",
            "-threads",
            "1",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    (std::fs::read(path).unwrap(), "mov,mp4,m4a,3gp,3g2,mj2")
}

fn serve(
    data: Vec<u8>,
    container: &'static str,
    sound: Vec<u8>,
    preselect: bool,
) -> (String, std::thread::JoinHandle<usize>) {
    assert!(data.len() < 1_048_576);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        // The details route reads PlaybackInfo and credits first. The
        // player then opens the chosen sidecars before any preview calls.
        let steps = if preselect {
            vec![0, 1, 2, 9, 2, 10, 3, 4, 7, 5, 6]
        } else if sound.is_empty() {
            vec![0, 1, 2, 3, 4, 5, 6]
        } else {
            vec![0, 1, 2, 3, 4, 5, 6, 7]
        };
        let mut steps = std::collections::VecDeque::from(steps);
        let mut audio_requests = 0;
        while let Some(step) = steps.pop_front() {
            let mut socket = None;
            assert!(wait_for(|| {
                socket = listener.accept().ok();
                socket.is_some()
            }));
            let (mut client, _) = socket.unwrap();
            client.set_nonblocking(false).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut input = BufReader::new(&client);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let mut length = 0;
            let mut fields = String::new();
            for header in input.by_ref().lines() {
                let header = header.unwrap().to_ascii_lowercase();
                if header.is_empty() {
                    break;
                }
                if let Some(value) = header.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                fields.push_str(&header);
                fields.push('\n');
            }
            input.read_exact(&mut vec![0; length]).unwrap();
            assert!(!line.contains("synthetic-secret"));
            if step > 0 {
                assert!(fields.contains("token=\"synthetic-secret\""));
            }
            let (status, extra, bytes) = match step {
                0 => (200, String::new(), json!({"User":{"Name":"Harbour"},"AccessToken":"synthetic-secret"}).to_string().into_bytes()),
                1 => (200, String::new(), json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]}).to_string().into_bytes()),
                2 => (200, String::new(), json!({"MediaSources":[{"Id":EDITION,"Protocol":"File","SupportsDirectPlay":true,"Container":container,"MediaStreams":[
                       {"Type":"Subtitle","Index":8,"Codec":"srt","Language":"eng","IsExternal":true,"IsHearingImpaired":true},
                       {"Type":"Audio","Index":1,"Codec":"aac","Language":"eng"},
                       {"Type":"Audio","Index":7,"Codec":"aac","Language":"rus","Path":"/movies/Film.ru.m4a","IsExternal":true}
                    ]}]}).to_string().into_bytes()),
                9 => {
                    assert!(line.contains("People"));
                    (200,String::new(),json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]}).to_string().into_bytes())
                }
                10 => {
                    assert!(line.contains("/Subtitles/8/0/Stream.srt"));
                    (200,String::new(),b"1\n00:00:00,000 --> 00:00:01,900\nHarbour\n".to_vec())
                }
                3 | 4 => {
                    let last = if step == 3 {0} else {data.len()-1};
                    assert!(line.starts_with(&format!("GET /Videos/{MOVIE}/stream?")));
                    assert!(fields.contains(&format!("range: bytes=0-{last}\n")));
                    (206, format!("Content-Range: bytes 0-{last}/{}\r\n",data.len()),data[..=last].to_vec())
                }
                5 => {
                    assert!(line.starts_with("GET /Items?"));
                    assert!(line.contains(MOVIE) && line.contains("Trickplay"));
                    let manifest = json!({"Items":[{"Id":MOVIE,"Trickplay":{(EDITION):{"160":{
                        "Width":160,"Height":90,"TileWidth":2,"TileHeight":1,
                        "ThumbnailCount":2,"Interval":1000
                    }}}}]});
                    (200, String::new(), manifest.to_string().into_bytes())
                }
                6 => {
                    assert!(line.starts_with(&format!("GET /Videos/{MOVIE}/Trickplay/160/0.jpg?")));
                    assert!(line.contains(EDITION));
                    (200, "Content-Type: image/jpeg\r\n".into(), trickplay_sheet())
                }
                7 => {
                    assert!(line.starts_with(&format!("GET /OKPlayer/Audio/{MOVIE}/{EDITION}/7 ")));
                    audio_requests += 1;
                    std::thread::sleep(Duration::from_millis(100));
                    let last = if fields.contains("range: bytes=0-0\n") {
                        steps.push_front(7);
                        0
                    } else {
                        let requested_end = fields
                            .lines()
                            .find_map(|h| h.strip_prefix("range: bytes=0-"))
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        assert!((sound.len() - 1..1 << 20).contains(&requested_end));
                        sound.len() - 1
                    };
                    (206, format!("Content-Range: bytes 0-{last}/{}\r\nContent-Type: audio/mp4\r\nETag: \"sidecar1\"\r\n", sound.len()),sound[..=last].to_vec())
                }
                _ => unreachable!(),
            };
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                bytes.len()
            )
            .unwrap();
            client.write_all(&bytes).unwrap();
        }
        audio_requests
    });
    (address, worker)
}

#[test]
fn direct_play_reaches_the_main_player_seeks_and_leaves_no_history() {
    exercise_playback(false);
}

#[test]
fn movie_page_keeps_server_subtitle_name_and_hides_import_tag() {
    exercise_playback(true);
}

/// The server sends the film of [`long_subtitle`] as fast as it plays, 24 Mbit/s, and is at most this
/// much ahead. The sockets of some systems take ten megabytes at once: the rest of the film would be
/// with the player before the server goes away, and nothing would break off.
const FILM_BYTES_PER_SECOND: f64 = 3_000_000.0;
const FILM_BYTES_AHEAD: f64 = 1_000_000.0;

/// A server that answers any number of requests until it goes away. While it hangs, the middle of
/// the film does not come, and after a while the connection closes.
fn serve_film(data: Vec<u8>, container: &'static str) -> (String, Flag, Flag) {
    serve_film_with(data, container, json!([]))
}

/// `streams`: what the server tells about the tracks of the film.
fn serve_film_with(data: Vec<u8>, container: &'static str, streams: Value) -> (String, Flag, Flag) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let data = std::sync::Arc::new(data);
    let away = std::sync::Arc::new(AtomicBool::new(false));
    let gone = std::sync::Arc::clone(&away);
    let hangs = std::sync::Arc::new(AtomicBool::new(false));
    let hanging = std::sync::Arc::clone(&hangs);
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            if gone.load(Ordering::SeqCst) {
                continue;
            }
            let gone = std::sync::Arc::clone(&gone);
            let hangs = std::sync::Arc::clone(&hanging);
            let data = std::sync::Arc::clone(&data);
            let streams = streams.clone();
            std::thread::spawn(move || {
                let mut input = BufReader::new(client.try_clone().unwrap());
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let (mut length, mut range) = (0, (0, data.len() - 1));
                for header in input.by_ref().lines() {
                    let header = header.unwrap().to_ascii_lowercase();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(value) = header.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if let Some((from, to)) = header
                        .strip_prefix("range: bytes=")
                        .and_then(|value| value.split_once('-'))
                    {
                        let last = data.len() - 1;
                        range = (from.parse().unwrap(), to.parse().unwrap_or(last).min(last));
                    }
                }
                input.read_exact(&mut vec![0; length]).unwrap();
                let of_film = line.contains("/stream?");
                let (status, extra, body) = if of_film {
                    let (from, to) = range;
                    let extra = format!("Content-Range: bytes {from}-{to}/{}\r\n", data.len());
                    (206, extra, data[from..=to].to_vec())
                } else {
                    let reply = if line.contains("Authenticate") {
                        json!({"User":{"Name":"Harbour"},"AccessToken":"synthetic-secret"})
                    } else if line.contains("PlaybackInfo") {
                        json!({"MediaSources":[{"Id":EDITION,"Protocol":"File",
                            "SupportsDirectPlay":true,"Container":container,"MediaStreams":streams}]})
                    } else if line.contains("/Ancestors") {
                        json!([{"Id":"00000000000000000000000000000001","Name":"Movies","Type":"CollectionFolder"}])
                    } else {
                        json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]})
                    };
                    (200, String::new(), reply.to_string().into_bytes())
                };
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                    body.len()
                );
                // The player can go away in the middle of an answer.
                if client.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let middle = data.len() * 3 / 10..data.len() * 9 / 10;
                let since = Instant::now();
                for (index, part) in body.chunks(65536).enumerate() {
                    let at = range.0 + index * 65536;
                    if of_film && middle.contains(&at) && hangs.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(1500));
                        return;
                    }
                    let due = ((index * 65536) as f64 - FILM_BYTES_AHEAD) / FILM_BYTES_PER_SECOND;
                    while of_film
                        && since.elapsed().as_secs_f64() < due
                        && !gone.load(Ordering::SeqCst)
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    // Closed in good order, before everything that was promised.
                    if gone.load(Ordering::SeqCst) || client.write_all(part).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (address, away, hangs)
}

type Flag = std::sync::Arc<std::sync::atomic::AtomicBool>;

/// Six seconds of picture and sound with a subtitle until 9.5 s: the file says it is longer than
/// what plays. Some megabytes, so that the engine needs the server again and again.
fn long_subtitle(root: &Path) -> Option<Vec<u8>> {
    let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default())?;
    let text = root.join("long.srt");
    std::fs::write(&text, "1\n00:00:00,100 --> 00:00:09,500\nHarbour\n").unwrap();
    let path = root.join("film.mkv");
    let made = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .args(["testsrc2=s=640x360:r=24:d=6", "-f", "lavfi", "-i"])
        .args(["sine=440:d=6", "-i"])
        .arg(&text)
        .args(["-map", "0", "-map", "1", "-map", "2", "-c:a", "aac"])
        .args(["-c:s", "srt", "-c:v", "mpeg4", "-g", "12", "-b:v", "24M"])
        .args(["-minrate", "24M", "-maxrate", "24M", "-bufsize", "24M"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let film = std::fs::read(path).unwrap();
    assert!(film.len() > 12 << 20, "{} bytes", film.len());
    Some(film)
}

/// A library film that plays from `place`, and what the session told since.
struct LibraryFilm {
    session: Session,
    library: Jellyfin,
    away: Flag,
    hangs: Flag,
    rounds: usize,
    ends: usize,
    failures: Vec<String>,
}

impl LibraryFilm {
    fn plays(root: &Path, repeats: bool, place: f64) -> Option<Self> {
        Self::opens(root, repeats, place, false)
    }

    fn opens(root: &Path, repeats: bool, place: f64, hanging: bool) -> Option<Self> {
        use okp_session::playlist::{PlaylistAction, RepeatMode};
        use okp_session::protocol::MpvOption;
        let film = long_subtitle(root)?;
        let mut library = Jellyfin::default();
        let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
        let (server, away, hangs) = serve_film(film, "mkv");
        hangs.store(hanging, std::sync::atomic::Ordering::SeqCst);
        send(json!({"action":"login","server":server,"username":"Harbour","password":"demo"}));
        send(json!({"action":"recent"}));
        let prepared = send(json!({"action":"play","id":MOVIE}));
        let mut config = headless_config(root);
        // Little stays in memory, as with a film of an ordinary length.
        for (name, value) in [
            ("demuxer-max-bytes", "65536"),
            ("demuxer-max-back-bytes", "0"),
        ] {
            config.mpv_options.push(MpvOption {
                name: name.to_owned(),
                value: value.to_owned(),
            });
        }
        let session = Session::new(&config).expect("libmpv starts");
        session.dispatch(&Command::Open {
            source: MediaSource::url(prepared["stream"].as_str().unwrap()),
            resume_from: Some(place),
            audio_track: None,
            subtitle_track: None,
        });
        if repeats {
            let mode = RepeatMode::One;
            let action = PlaylistAction::SetRepeat { mode };
            session.dispatch(&Command::Playlist { action });
        }
        assert!(wait_for(|| session.snapshot().duration.is_some()));
        assert!(session.snapshot().duration.unwrap() > 9.0);
        session.dispatch(&Command::SetPaused { paused: false });
        Some(Self {
            session,
            library,
            away,
            hangs,
            rounds: 0,
            ends: 0,
            failures: Vec::new(),
        })
    }

    fn look(&mut self) {
        use okp_session::protocol::SnapshotChange;
        for event in self.session.drain_events() {
            match event {
                Event::FilmRepeated {} => self.rounds += 1,
                Event::Error { message, .. } => self.failures.push(message),
                Event::SnapshotChanged { changes } => {
                    let ended = |change: &&SnapshotChange| {
                        matches!(
                            change,
                            SnapshotChange::Status {
                                value: Status::Ended | Status::Paused
                            }
                        )
                    };
                    self.ends += changes.iter().filter(ended).count();
                }
                _ => {}
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let there = wait_for(|| {
            self.look();
            done(self)
        });
        let Self {
            rounds, failures, ..
        } = self;
        let snapshot = self.session.snapshot();
        assert!(there, "{what}: {rounds} rounds, {failures:?}, {snapshot:?}");
    }
}

/// #1760: the address of a library film opens once, so a repeat stays in the open stream, with
/// everything the viewer chose. The account that goes away ends it with one failure.
#[test]
fn a_library_film_repeats_in_its_open_stream_until_its_account_leaves() {
    use okp_session::protocol::{EndReason, TrackKind};
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-repeat");
    let Some(mut film) = LibraryFilm::plays(root.path(), true, 4.0) else {
        return;
    };
    let text = |film: &LibraryFilm| {
        let tracks = film.session.snapshot().tracks;
        let text = tracks.iter().find(|it| it.kind == TrackKind::Subtitle);
        text.map(|text| (text.id, text.selected))
    };
    film.until("the tracks are there", |film| text(film).is_some());
    let (id, on) = text(&film).unwrap();
    let id = (!on).then_some(id);
    film.session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Subtitle,
        id,
    });
    film.until("the choice is there", |film| {
        text(film).is_some_and(|(_, now)| now != on)
    });
    film.look();
    film.ends = 0;
    film.until("two rounds", |film| film.rounds == 2);
    assert_eq!((film.ends, film.failures.len()), (0, 0));
    assert_eq!(text(&film).unwrap().1, !on, "the choice stays");
    film.library = Jellyfin::default();
    film.until("it ends", |film| film.ends > 0);
    film.look();
    assert_eq!(film.failures.len(), 1, "one card: {:?}", film.failures);
    assert_eq!(film.rounds, 2);
    assert_eq!(film.session.snapshot().end_reason, Some(EndReason::Error));
    drop(film);
    root.close().unwrap();
}

/// #1762: a server that goes away in the middle is not the end of the film.
#[test]
fn a_library_film_that_is_cut_short_says_so() {
    use okp_session::protocol::EndReason;
    let _lock = engine_lock();
    for repeats in [false, true] {
        let root = unique_temp_dir("okp-jellyfin-cut");
        let Some(mut film) = LibraryFilm::plays(root.path(), repeats, 0.0) else {
            return;
        };
        film.until("it plays", |film| {
            film.session.snapshot().time_pos.is_some_and(|at| at > 0.3)
        });
        film.away.store(true, std::sync::atomic::Ordering::SeqCst);
        film.until("a card", |film| !film.failures.is_empty());
        assert_eq!(film.rounds, 0);
        assert_eq!(
            film.failures,
            [okp_session::repeat_round::BROKE_OFF],
            "repeats: {repeats}"
        );
        assert_eq!(film.session.snapshot().end_reason, Some(EndReason::Error));
        drop(film);
        root.close().unwrap();
    }
}

/// The server hangs before it refuses: until then the clock shows the target of the seek, and the
/// session says that this is no place yet.
#[test]
fn a_seek_that_waits_for_the_server_is_told_as_under_way() {
    use okp_session::protocol::SessionSnapshot;
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-hangs");
    let Some(film) = LibraryFilm::plays(root.path(), false, 0.0) else {
        return;
    };
    assert!(wait_for(|| {
        film.session.snapshot().time_pos.is_some_and(|at| at > 0.3)
    }));
    film.hangs.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut shown: SessionSnapshot = film.session.snapshot();
    film.session.drain_events();
    film.session.dispatch(&Command::Seek {
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
        seconds: 5.0,
    });
    let (mut waited, mut places, mut cut) = (false, Vec::new(), None);
    assert!(wait_for(|| {
        let mut failed = false;
        for event in film.session.drain_events() {
            match event {
                Event::SnapshotChanged { changes } => {
                    for change in &changes {
                        shown.apply(change);
                    }
                    let there = shown.time_pos.unwrap_or(0.0);
                    waited |= shown.seeking && there > 4.0;
                    if !shown.seeking {
                        places.push(there);
                    }
                }
                Event::FilmCutShort { place } => cut = Some(place),
                Event::Error { .. } => failed = true,
                _ => {}
            }
        }
        failed
    }));
    assert!(waited, "the server did not hang: {places:?}");
    assert!(places.iter().all(|at| *at < 2.5), "{places:?}");
    assert!(cut.is_some_and(|at| at > 0.2 && at < 2.5), "{cut:?}");
    drop(film);
    root.close().unwrap();
}

/// The server comes back while the film is paused, and the viewer seeks again. That is a place at
/// once, and the end that the film then plays to is the end.
#[test]
fn a_film_whose_server_came_back_is_watched_to_its_end() {
    use std::sync::atomic::Ordering;
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-back");
    let Some(mut film) = LibraryFilm::plays(root.path(), true, 0.0) else {
        return;
    };
    let place = |film: &LibraryFilm| film.session.snapshot().time_pos;
    let seek = |film: &LibraryFilm, seconds| {
        film.session.dispatch(&Command::Seek {
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
            seconds,
        });
    };
    film.until("it plays", |film| place(film).is_some_and(|at| at > 0.3));
    film.session.dispatch(&Command::SetPaused { paused: true });
    film.away.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(200));
    seek(&film, 5.0);
    std::thread::sleep(Duration::from_secs(2));
    assert!(place(&film).is_some_and(|at| at < 2.5), "it was refused");
    film.away.store(false, Ordering::SeqCst);
    seek(&film, 4.5);
    film.until("the new place, still paused", |film| {
        place(film).is_some_and(|at| (at - 4.5).abs() < 0.2)
    });
    film.session.dispatch(&Command::SetPaused { paused: false });
    film.until("it was watched to its end", |film| film.rounds == 1);
    assert_eq!(film.failures, [] as [&str; 0]);
    drop(film);
    root.close().unwrap();
}

/// The server hangs on the first seek, and the viewer seeks further before that read fails. The film
/// goes on from there, and the end that it plays to is the end.
#[test]
fn a_film_that_left_a_hanging_seek_is_watched_to_its_end() {
    use std::sync::atomic::Ordering;
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-left");
    let Some(mut film) = LibraryFilm::plays(root.path(), true, 0.0) else {
        return;
    };
    let place = |film: &LibraryFilm| film.session.snapshot().time_pos;
    film.until("it plays", |film| place(film).is_some_and(|at| at > 0.3));
    let seek = |film: &LibraryFilm, seconds| {
        film.session.dispatch(&Command::Seek {
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
            seconds,
        });
        std::thread::sleep(Duration::from_millis(400));
    };
    film.hangs.store(true, Ordering::SeqCst);
    seek(&film, 3.0);
    assert!(film.session.snapshot().seeking, "the server hangs");
    film.hangs.store(false, Ordering::SeqCst);
    seek(&film, 4.5);
    film.until("it was watched to its end", |film| {
        film.rounds == 1 || !film.failures.is_empty()
    });
    assert_eq!(film.failures, [] as [&str; 0]);
    drop(film);
    root.close().unwrap();
}

/// The film goes on from a kept place, and the connection breaks before its first picture. The
/// engine, which holds the end, then stands at the full length, and that is no place.
#[test]
fn a_film_that_breaks_before_its_first_picture_tells_no_place() {
    use okp_session::protocol::SnapshotChange;
    let _lock = engine_lock();
    for paused in [false, true] {
        let root = unique_temp_dir("okp-jellyfin-first");
        let Some(film) = LibraryFilm::opens(root.path(), true, 4.0, true) else {
            return;
        };
        film.session.dispatch(&Command::SetPaused { paused });
        let (mut told, mut cut) = (Vec::new(), None);
        let mut look = || {
            let mut failed = false;
            for event in film.session.drain_events() {
                match event {
                    Event::SnapshotChanged { changes } => {
                        told.extend(changes.into_iter().filter_map(|change| match change {
                            SnapshotChange::TimePos { value } => value,
                            _ => None,
                        }));
                    }
                    Event::FilmCutShort { place } => cut = Some(place),
                    Event::Error { .. } => failed = true,
                    _ => {}
                }
            }
            failed
        };
        if paused {
            let since = std::time::Instant::now();
            assert!(wait_for(|| {
                assert!(!look(), "it waits for Play");
                since.elapsed() > Duration::from_secs(4)
            }));
            film.session.dispatch(&Command::SetPaused { paused: false });
        }
        assert!(wait_for(&mut look), "a card");
        assert!(told.iter().all(|at| *at < 4.5), "paused {paused}: {told:?}");
        assert_eq!(cut, None, "paused {paused}: the kept place stays");
        drop(film);
        root.close().unwrap();
    }
}

/// The server is gone when the viewer seeks. libmpv puts itself at the end of the film then, and
/// that is not where the viewer was: nobody may be told it, not while paused either.
#[test]
fn a_refused_seek_never_tells_the_end_as_the_place() {
    use okp_session::protocol::SnapshotChange;
    let _lock = engine_lock();
    for (repeats, paused) in [(true, false), (true, true), (false, false)] {
        let root = unique_temp_dir("okp-jellyfin-refused");
        let stands = if paused {
            Status::Paused
        } else {
            Status::Playing
        };
        let mut seen = Vec::new();
        let (film, before) = loop {
            let Some(mut film) = LibraryFilm::plays(root.path(), repeats, 0.0) else {
                return;
            };
            film.until("it plays", |film| {
                film.session.snapshot().time_pos.is_some_and(|at| at > 0.3)
            });
            film.session.dispatch(&Command::SetPaused { paused });
            film.until("it stands or plays", |film| {
                film.session.snapshot().status == stands
            });
            let before = film.session.snapshot().time_pos;
            film.session.drain_events();
            film.away.store(true, std::sync::atomic::Ordering::SeqCst);
            // What was read before lasts for a quarter of a second. When a busy computer needs
            // longer, the film has broken off by itself, and there is no seek to refuse.
            let now = film.session.snapshot();
            if let Some(before) = before
                && now.status == stands
                && now.time_pos.is_some()
            {
                break (film, before);
            }
            seen.push((before, now.status, now.time_pos));
            assert!(
                seen.len() < 10,
                "it always breaks before the seek: {seen:?}"
            );
        };
        film.session.dispatch(&Command::Seek {
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
            seconds: 5.0,
        });
        let mut told = Vec::new();
        let mut failed = false;
        let mut cut = None;
        let mut look = |film: &LibraryFilm| {
            for event in film.session.drain_events() {
                match event {
                    Event::SnapshotChanged { changes } => {
                        told.extend(changes.into_iter().filter_map(|change| match change {
                            SnapshotChange::TimePos { value } => value,
                            _ => None,
                        }));
                    }
                    Event::FilmCutShort { place } => cut = Some(place),
                    Event::Error { .. } => failed = true,
                    _ => {}
                }
            }
            (told.last().copied(), failed, cut)
        };
        if paused {
            // The engine comes to stand at the end, and the viewer still sees the old place.
            std::thread::sleep(Duration::from_secs(2));
            let (last, failed, _) = look(&film);
            assert!(!failed, "it waits for Play");
            assert!(
                last.is_none_or(|at| (at - before).abs() < 0.2),
                "{last:?}, {before}"
            );
            film.session.dispatch(&Command::SetPaused { paused: false });
        }
        assert!(wait_for(|| look(&film).1));
        let (_, _, cut) = look(&film);
        let cut = cut.expect("the place");
        assert!((cut - before).abs() < 1.0, "{cut}, not {before}");
        assert!(
            told.iter().all(|at| *at <= 5.1),
            "the end was told: {told:?}"
        );
        drop(film);
        root.close().unwrap();
    }
}

/// #1848: what the viewer picks on the page of a film is the choice for it. Neither the language that
/// was chosen last nor its absence changes that, also when the film opens once more.
#[test]
fn what_was_picked_on_the_page_goes_before_the_last_choice() {
    use okp_session::protocol::{SubtitleAction, TrackKind};
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-page");
    let text = root.path().join("text.srt");
    std::fs::write(&text, "1\n00:00:00,100 --> 00:00:01,500\nHarbour\n").unwrap();
    let path = root.path().join("film.mkv");
    let made = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .args(["testsrc2=s=176x100:r=24:d=2", "-i"])
        .arg(&text)
        .args(["-map", "0", "-map", "1", "-map", "1", "-c:v", "mpeg4"])
        .args(["-c:s", "srt", "-metadata:s:s:0", "language=eng"])
        .args(["-metadata:s:s:1", "language=rus", "-disposition:s:0", "0"])
        .args(["-disposition:s:1", "default"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let streams = json!([{"Type":"Video","Index":0,"Codec":"mpeg4"},
        {"Type":"Subtitle","Index":1,"Codec":"subrip","Language":"eng","IsExternal":false,
            "IsHearingImpaired":true},
        {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"rus","IsExternal":false,
            "IsDefault":true}]);
    let (server, _, _) = serve_film_with(std::fs::read(path).unwrap(), "mkv", streams);
    let mut library = Jellyfin::default();
    let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
    send(json!({"action":"login","server":server,"username":"Harbour","password":"demo"}));
    send(json!({"action":"recent"}));
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let open = |stream: &str| {
        let before = generation(&session);
        let reply = session.dispatch(&Command::Open {
            source: MediaSource::url(stream),
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        });
        assert!(
            matches!(reply, DispatchResult::Accepted { .. }),
            "{reply:?}"
        );
        assert!(wait_for(|| {
            let snapshot = session.snapshot();
            let tracks = snapshot.tracks.iter();
            generation(&session) != before
                && snapshot.status == Status::Paused
                && tracks.filter(|t| t.kind == TrackKind::Subtitle).count() == 2
        }));
        // What the rule sends comes after the tracks.
        std::thread::sleep(Duration::from_millis(400));
        // The menu has the words of the page (#1881).
        let QueryResult::Tracks { tracks: menu } = session.query(&Query::Tracks {}) else {
            panic!("no tracks");
        };
        let menu: Vec<_> = menu
            .subtitles
            .iter()
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(menu, ["Off", "English · SDH", "Русский"]);
        let snapshot = session.snapshot();
        let mut tracks = snapshot.tracks.iter();
        let on = tracks.find(|t| t.kind == TrackKind::Subtitle && t.selected);
        on.map(|track| track.id)
    };
    for last in [None, Some("ru,rus")] {
        session.dispatch(&Command::Subtitles {
            action: SubtitleAction::UpdateSettings {
                scale: None,
                position: None,
                style: None,
                default_language: last.map(str::to_owned),
                clear_default_language: last.is_none(),
                auto_load_external: None,
            },
        });
        for (picked, expected) in [
            (None, last.map(|_| 2)),
            (Some(1), Some(1)),
            (Some(-1), None),
        ] {
            let mut play = json!({"action":"play","id":MOVIE});
            if let Some(subtitle) = picked {
                let page = send(json!({"action":"details","id":MOVIE}));
                play["version"] = EDITION.into();
                play["selection"] =
                    json!({"revision":page["versions"][0]["revision"],"subtitle":subtitle});
            }
            let prepared = send(play);
            let stream = prepared["stream"].as_str().expect("a stream");
            assert_eq!(open(stream), expected, "{last:?}, picked {picked:?}");
            if picked.is_some() {
                assert_eq!(open(stream), expected, "{last:?}, {picked:?} once more");
            }
        }
    }
    drop(session);
    drop(library);
    root.close().unwrap();
}

fn generation(session: &Session) -> u64 {
    match session.query(&Query::SceneSelection {}) {
        QueryResult::SceneSelection {
            source_generation, ..
        } => source_generation,
        other => panic!("missing playback generation: {other:?}"),
    }
}

fn exercise_playback(preselect: bool) {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin");
    let (data, container) = fixture(root.path());
    if preselect && container == "wav" {
        return;
    }
    let mut sound = Vec::new();
    if container != "wav" {
        let path = root.path().join("direct.ru.m4a");
        let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default()).unwrap();
        assert!(
            std::process::Command::new(ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=880:d=2",
                    "-ac",
                    "2",
                    "-c:a",
                    "aac",
                    "-metadata:s:a:0",
                    "language=rus"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        sound = std::fs::read(path).unwrap();
    }
    let (server, worker) = serve(data, container, sound, preselect);
    let mut library = Jellyfin::default();
    let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
    assert_eq!(
        send(json!({"action":"login","server":server,"username":"Harbour","password":"demo"}))["user"],
        "Harbour"
    );
    assert_eq!(send(json!({"action":"recent"}))["items"][0]["id"], MOVIE);
    let prepared = if preselect {
        let page = send(json!({"action":"details","id":MOVIE}));
        let revision = page["versions"][0]["revision"].as_str().unwrap();
        send(json!({"action":"play","id":MOVIE,"version":EDITION,
            "selection":{"revision":revision,"audio":7,"subtitle":8}}))
    } else {
        send(json!({"action":"play","id":MOVIE}))
    };
    let stream = prepared["stream"].as_str().unwrap();
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let result = session.dispatch(&Command::Open {
        source: MediaSource::url(stream),
        resume_from: Some(0.5),
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Paused
                && snapshot.duration.is_some_and(|d| (d - 2.0).abs() < 0.1)
        }),
        "{:?}",
        session.snapshot()
    );
    if container != "wav" {
        assert!(wait_for(|| session.snapshot().video.is_some()));
    }
    assert!(
        wait_for(|| session.snapshot().title.as_deref() == Some("By the Sea")),
        "{:?}",
        session.snapshot()
    );
    if preselect {
        use okp_session::protocol::TrackKind;
        for kind in [TrackKind::Audio, TrackKind::Subtitle] {
            assert!(
                wait_for(|| session
                    .snapshot()
                    .tracks
                    .iter()
                    .any(|t| t.kind == kind && t.external && t.selected)),
                "{:?}",
                session.snapshot().tracks
            );
        }
        // It is one of the server's, whatever its temporary file is called.
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("no tracks");
        };
        assert_eq!(tracks.subtitles[1].label, "English · SDH");
        assert!(tracks.subtitles[1].selected);
        check_subtitle_import_names(&session, root.path());
        let information = session.query(&Query::MediaInformation {
            app_build: "test".to_owned(),
            platform: "test".to_owned(),
        });
        let told = format!("{information:?}");
        assert!(
            told.contains("Jellyfin") && !told.contains(".srt"),
            "{told}"
        );
    }
    let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
        panic!("expected seek details")
    };
    assert_eq!(view.preview_capability, PreviewCapability::LocalThumbnail);
    let mut pixels = vec![0; PREVIEW_FRAME_BYTES];
    let mut keys = Vec::new();
    // 0.8 s still belongs to the red tile. Local keyframe rounding would
    // choose 1.0 s, the blue tile. Both hovers must share one JPEG request.
    for (fraction, channel) in [(0.4, 2), (0.8, 0)] {
        let QueryResult::SeekPreview { preview } = session.query(&Query::SeekPreview { fraction })
        else {
            panic!("expected a hover")
        };
        assert_eq!(preview.source_generation, view.source_generation);
        let key = preview.thumbnail_key.expect("Trickplay frame scheduled");
        assert!(wait_for(|| session.drain_events().into_iter().any(
            |event| {
                matches!(event, Event::SeekPreviewReady { key: ready, source_generation }
                if ready == key && source_generation == view.source_generation)
            }
        )));
        assert!(session.copy_preview_frame(&key, &mut pixels));
        let center = (45 * 160 + 80) * 4;
        assert!(pixels[center + channel] > 225 && pixels[center + 2 - channel] < 30);
        keys.push(key);
    }
    let audio_ready = (!preselect && container != "wav").then(|| check_external_audio(&session));
    let audio_requests = worker.join().unwrap();
    if let Some(elapsed) = audio_ready {
        eprintln!(
            "Sidecar audio-ready: {audio_requests} HTTP requests, {} ms",
            elapsed.as_millis()
        );
        assert_eq!(audio_requests, 1);
    } else {
        assert_eq!(audio_requests, usize::from(preselect));
    }
    if !preselect && container != "wav" {
        check_jellyfin_subtitle_selection(&session, root.path());
    }
    let QueryResult::SeekPreview { preview } = session.query(&Query::SeekPreview { fraction: 0.6 })
    else {
        panic!("expected a cached hover")
    };
    assert!(preview.thumbnail_ready);
    assert_eq!(preview.thumbnail_key.as_ref(), keys.last());
    // The origin has stopped. Both arrow directions must still work inside
    // the buffered part of the movie, without a new connection.
    for (mode, seconds, expected) in [
        (SeekMode::Absolute, 1.25, 1.25),
        (SeekMode::Relative, -0.75, 0.50),
        (SeekMode::Relative, 0.75, 1.25),
    ] {
        assert!(matches!(
            session.dispatch(&Command::Seek {
                mode,
                precision: SeekPrecision::Exact,
                seconds,
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| session
                .snapshot()
                .time_pos
                .is_some_and(|s| (s - expected).abs() < 0.1)),
            "{:?}",
            session.snapshot()
        );
    }
    session.dispatch(&Command::Close {});
    assert!(
        keys.iter()
            .all(|key| !session.copy_preview_frame(key, &mut pixels))
    );
    assert!(matches!(
        session.query(&Query::History {
            query: HistoryQuery::Privacy {}
        }),
        QueryResult::History {
            result: HistoryQueryResult::Privacy {
                entry_count: 0,
                private_session: false,
                ..
            }
        }
    ));
    drop(session);
    drop(library);
    root.close().unwrap();
}

fn check_subtitle_import_names(session: &Session, root: &Path) {
    use okp_mpv::{Mpv, MpvEvent, TrackKind};

    let mut page_path = None;
    assert!(wait_for(|| {
        if let QueryResult::SubtitleNow { answer: Some(now) } =
            session.query(&Query::SubtitleNow {})
        {
            page_path = now.path;
        }
        page_path.is_some()
    }));
    let page_path = page_path.unwrap();

    let film = root.join("direct.mp4");
    let options = [
        ("vo", "null"),
        ("ao", "null"),
        ("pause", "yes"),
        ("sub-auto", "no"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    mpv.start_event_pump_without_audio_devices();
    mpv.load_file(&film).unwrap();
    assert!(wait_for(|| mpv
        .take_lifecycle_events()
        .iter()
        .any(|event| matches!(event, MpvEvent::FileLoaded { .. }))));

    let local_path = root.join("local.srt");
    std::fs::write(&local_path, "1\n00:00:00,000 --> 00:00:01,900\nLocal\n").unwrap();
    // Both imports get internal IDs from the same path used by the GTK shell.
    mpv.import_subtitle_async(&page_path, "Raw mpv title", "eng", 41)
        .unwrap();
    mpv.import_subtitle_async(local_path.to_str().unwrap(), "Local captions", "eng", 42)
        .unwrap();
    assert!(wait_for(|| mpv
        .observed_tracks()
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .count()
        == 2));
    let tracks = mpv.observed_tracks();
    let title = |path: &str| {
        tracks
            .iter()
            .find(|track| track.external_filename.as_deref() == Some(path))
            .and_then(|track| track.title.as_deref())
    };
    assert_eq!(title(&page_path), Some("Jellyfin · English · SDH"));
    assert_eq!(title(local_path.to_str().unwrap()), Some("Local captions"));
}

fn check_jellyfin_subtitle_selection(session: &Session, root: &Path) {
    use okp_session::protocol::SubtitleAction;
    let QueryResult::SceneSelection {
        source_generation, ..
    } = session.query(&Query::SceneSelection {})
    else {
        panic!("missing playback generation");
    };
    let preload = |language: &str| {
        let path = root.join(format!("Jellyfin.{language}.srt"));
        std::fs::write(&path, "1\n00:00:00,100 --> 00:00:01,500\nHello\n").unwrap();
        let path = path.to_str().unwrap().to_owned();
        assert_eq!(
            session.dispatch(&Command::Subtitles {
                action: SubtitleAction::PreloadJellyfin {
                    path: path.clone(),
                    language: language.to_owned(),
                    name: Some("English · SDH".to_owned()),
                    source_generation,
                    kept: false,
                    location: None,
                },
            }),
            DispatchResult::Applied {}
        );
        path
    };
    let rows = || {
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("no tracks");
        };
        tracks.subtitles
    };
    let first = preload("eng");
    assert!(wait_for(|| rows().len() == 2));
    assert!(rows()[0].selected, "Off must remain selected");
    assert_eq!(rows()[1].label, "English · SDH");
    assert!(matches!(
        session.dispatch(&Command::AddSubtitle {
            path: first.clone()
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| rows()[1].selected));
    assert_eq!(
        rows().len(),
        2,
        "explicit selection reuses the preloaded file"
    );
    // The engine itself tells of a choice at once. A busy machine can keep it from answering.
    let now = || {
        let mut answer = None;
        assert!(wait_for(|| {
            let QueryResult::SubtitleNow { answer: it } = session.query(&Query::SubtitleNow {})
            else {
                panic!("no answer of its kind");
            };
            answer = it;
            answer.is_some()
        }));
        let answer = answer.unwrap();
        assert_eq!(answer.source_generation, source_generation);
        (answer.track_id, answer.path)
    };
    let id = rows()[1].id;
    for choice in [None, id] {
        let command = Command::SelectTrack {
            kind: okp_session::protocol::TrackKind::Subtitle,
            id: choice,
        };
        assert!(matches!(
            session.dispatch(&command),
            DispatchResult::Accepted { .. }
        ));
        assert_eq!(now(), (choice, choice.map(|_| first.clone())));
    }
    assert!(wait_for(|| rows()[1].selected));
    preload("heb");
    assert!(wait_for(|| rows().len() == 3));
    assert!(
        rows()[1].selected,
        "a later sidecar must not replace the first"
    );
    assert!(!rows()[2].selected);
    // A styled file is taken as it is, and a kind that the server is not asked for is not.
    let hand_over = |name: &str| {
        let path = root.join(name);
        let line = "Dialogue: 0,0:00:00.10,0:00:01.50,Default,,0,0,0,,Hello";
        std::fs::write(&path, format!("[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n{line}\n")).unwrap();
        let action = SubtitleAction::PreloadJellyfin {
            path: path.to_str().unwrap().to_owned(),
            language: "jpn".to_owned(),
            name: None,
            source_generation,
            kept: false,
            location: None,
        };
        session.dispatch(&Command::Subtitles { action })
    };
    assert!(matches!(
        hand_over("Jellyfin.jpn.txt"),
        DispatchResult::Rejected { .. }
    ));
    assert_eq!(hand_over("Jellyfin.jpn.ass"), DispatchResult::Applied {});
    assert!(wait_for(|| rows().len() == 4));
    assert!(rows()[3].label.contains("ASS"), "{}", rows()[3].label);
    assert!(rows()[1].selected && !rows()[3].selected);
}

fn check_external_audio(session: &Session) -> Duration {
    use okp_session::protocol::TrackKind;
    let audio = || {
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("missing tracks")
        };
        tracks.audio
    };
    let menu = audio();
    assert_eq!(
        menu.len(),
        2,
        "the regular audio menu must offer the external language: {menu:?}"
    );
    assert!(menu[0].selected && !menu[1].selected && menu[1].label.contains("Русский"));
    let select = |id| {
        session.dispatch(&Command::SelectTrack {
            kind: TrackKind::Audio,
            id,
        })
    };
    let started = Instant::now();
    assert!(matches!(
        select(menu[1].id),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| session
            .snapshot()
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio
                && t.selected
                && t.external
                && t.lang.as_deref() == Some("rus"))),
        "{:?}",
        session.snapshot().tracks
    );
    let elapsed = started.elapsed();
    assert_eq!(audio().len(), 2);
    select(menu[0].id);
    assert!(wait_for(|| audio()[0].selected));
    select(audio()[1].id);
    assert!(wait_for(|| audio().len() == 2 && audio()[1].selected));
    elapsed
}

/// #1760: the row of a library film opens again, by each way there is.
#[test]
fn a_library_film_opens_again_from_its_row_after_its_end() {
    use okp_session::playlist::{PlaylistAction, QueueMode, RepeatMode};
    use okp_session::protocol::EndReason;
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-again");
    let Some(mut film) = LibraryFilm::plays(root.path(), false, 4.0) else {
        return;
    };
    let source = film.session.snapshot().source.unwrap();
    let at = |film: &LibraryFilm| film.session.snapshot().time_pos;
    let ended = |film: &LibraryFilm| film.session.snapshot().status == Status::Ended;
    film.until("its end", ended);
    let playlist = |film: &LibraryFilm, action| {
        film.session.dispatch(&Command::Playlist { action });
    };
    for way in ["a click", "Retry", "Previous", "Repeat All"] {
        match way {
            "a click" => playlist(&film, PlaylistAction::Jump { index: 0 }),
            "Retry" => {
                film.session.dispatch(&Command::Open {
                    source: source.clone(),
                    resume_from: None,
                    audio_track: None,
                    subtitle_track: None,
                });
            }
            "Previous" => {
                write_media_fixture(root.path());
                let tone = MediaSource::local(&tone_fixture(root.path()));
                let sources = vec![tone];
                let mode = QueueMode::Append;
                playlist(&film, PlaylistAction::Queue { sources, mode });
                playlist(&film, PlaylistAction::Jump { index: 1 });
                film.until("another one plays", |film| {
                    let snapshot = film.session.snapshot();
                    snapshot.source.as_ref() != Some(&source)
                        && snapshot.time_pos.is_some_and(|at| at > 0.1)
                });
                playlist(&film, PlaylistAction::Previous {});
            }
            _ => {
                playlist(&film, PlaylistAction::Remove { index: 1 });
                let mode = RepeatMode::All;
                playlist(&film, PlaylistAction::SetRepeat { mode });
                film.session.dispatch(&Command::Seek {
                    seconds: 5.0,
                    mode: SeekMode::Absolute,
                    precision: SeekPrecision::Exact,
                });
                film.until("it comes near its end", |film| {
                    at(film).is_some_and(|at| at > 4.5)
                });
            }
        }
        film.until(way, |film| {
            let snapshot = film.session.snapshot();
            snapshot.source.as_ref() == Some(&source)
                && snapshot.status == Status::Playing
                && snapshot.time_pos.is_some_and(|at| at > 0.05 && at < 3.0)
        });
        assert_eq!(film.failures, Vec::<String>::new(), "{way}");
        if way != "Previous" && way != "Repeat All" {
            film.until("its end again", ended);
            assert_eq!(film.session.snapshot().end_reason, Some(EndReason::Eof));
        }
    }
    drop(film);
    root.close().unwrap();
}

/// Retry goes on where the connection broke. As long as the server is away there is a card, and
/// the queue does not go round and round.
#[test]
fn a_library_film_goes_on_where_it_broke_off() {
    use okp_session::playlist::{PlaylistAction, RepeatMode};
    use std::sync::atomic::Ordering;
    let _lock = engine_lock();
    for mode in [RepeatMode::Off, RepeatMode::All] {
        let root = unique_temp_dir("okp-jellyfin-goes-on");
        let Some(mut film) = LibraryFilm::plays(root.path(), false, 2.0) else {
            return;
        };
        let action = PlaylistAction::SetRepeat { mode };
        film.session.dispatch(&Command::Playlist { action });
        let source = film.session.snapshot().source.unwrap();
        film.until("it plays", |film| {
            film.session.snapshot().time_pos.is_some_and(|at| at > 2.3)
        });
        film.away.store(true, Ordering::SeqCst);
        let mut place = None;
        assert!(wait_for(|| {
            for event in film.session.drain_events() {
                if let Event::FilmCutShort { place: at } = event {
                    place = Some(at);
                }
            }
            place.is_some()
        }));
        let place = place.unwrap();
        assert!(place > 2.2, "{place}");
        let retry = Command::Open {
            source,
            resume_from: None,
            audio_track: None,
            subtitle_track: None,
        };
        film.failures.clear();
        for tries in 1..=2 {
            film.session.dispatch(&retry);
            film.until("another card", |film| film.failures.len() >= tries);
            std::thread::sleep(Duration::from_millis(400));
            film.look();
            assert_eq!(film.failures.len(), tries, "{mode:?}: {:?}", film.failures);
            assert_eq!(film.session.snapshot().status, Status::Ended);
        }
        film.away.store(false, Ordering::SeqCst);
        film.session.dispatch(&retry);
        let mut first = None;
        assert!(wait_for(|| {
            let snapshot = film.session.snapshot();
            let plays = snapshot.status == Status::Playing;
            first = first.or(snapshot.time_pos.filter(|at| plays && *at > 0.0));
            first.is_some()
        }));
        let first = first.unwrap();
        assert!(
            (first - place).abs() < 0.6,
            "{mode:?}: {first}, not {place}"
        );
        drop(film);
        root.close().unwrap();
    }
}
