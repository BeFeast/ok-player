//! A loopback Jellyfin origin and a real libmpv on_load hook.
use super::super::jellyfin::TEST_TRACK_WAIT;
use super::{Mpv, MpvEvent, TrackKind, enter_real_mpv_case, unique_temp_dir};
use okp_core::jellyfin::{self, Jellyfin};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const ITEM: &str = "51d0a6ed629f4ef78fbe19b4c451952b";
const CUT: &str = "61d0a6ed629f4ef78fbe19b4c451952b";
const SUBTITLE: &str = "1\n00:00:00,000 --> 00:00:01,000\nTest subtitle\n";

const LONG_TRACK_WAIT: Duration = Duration::from_secs(30);
const SHORT_TRACK_WAIT: Duration = Duration::from_secs(1);
const TEST_TIMEOUT: Duration = Duration::from_secs(8);
const RESPONSE_HOLD: Duration = Duration::from_secs(45);

enum PlaybackInfo {
    Fail,
    Hold {
        entered: Sender<()>,
        release: Receiver<()>,
        answered: Sender<()>,
    },
}

fn movie(root: &Path) -> Vec<u8> {
    let text = root.join("captions.srt");
    fs::write(&text, SUBTITLE).unwrap();
    let file = root.join("movie.mkv");
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=32x32:rate=5:duration=2",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=channel_layout=mono:sample_rate=8000:d=2",
            "-i",
        ])
        .arg(text)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-map",
            "2:s",
            "-map",
            "2:s",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
            "-c:s",
            "srt",
            "-threads",
            "1",
        ])
        .arg(&file)
        .status()
        .unwrap();
    assert!(status.success());
    fs::read(file).unwrap()
}

fn respond(mut socket: TcpStream, media: &[u8], row: &Value, next: &Mutex<Option<PlaybackInfo>>) {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let Some(path) = line.split_whitespace().nth(1) else {
        return;
    };
    let mut range = None;
    let mut posted = 0;
    for line in reader.by_ref().lines() {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        if key.eq_ignore_ascii_case("range") {
            range = Some(value.trim().to_owned());
        } else if key.eq_ignore_ascii_case("content-length") {
            posted = value.trim().parse().unwrap();
        }
    }
    // What is left unread resets the connection, and then the answer can be lost.
    std::io::copy(&mut reader.take(posted), &mut std::io::sink()).unwrap();
    if path.starts_with("/Videos/") {
        let range = range.as_deref().unwrap().strip_prefix("bytes=").unwrap();
        let (from, to) = range.split_once('-').unwrap();
        let from = from.parse::<usize>().unwrap();
        let to = to.parse::<usize>().unwrap().min(media.len() - 1);
        let body = &media[from..=to];
        let _ = write!(
            socket,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            media.len(), body.len()
        ).and_then(|()| socket.write_all(body));
        return;
    }

    let mut sent = None;
    let (mut status, mut body) = (200, json!({"Items":[row],"TotalRecordCount":1}));
    if path == "/Users/AuthenticateByName" {
        body = json!({"User":{"Name":"Tester","Id":"00000000000000000000000000000011"},
            "ServerId":"00000000000000000000000000000022","AccessToken":"fixture-token"});
    } else if path.ends_with("/PlaybackInfo") {
        let response = next.lock().unwrap().take();
        match response {
            Some(PlaybackInfo::Fail) => status = 503,
            Some(PlaybackInfo::Hold {
                entered,
                release,
                answered,
            }) => {
                let _ = entered.send(());
                let _ = release.recv_timeout(RESPONSE_HOLD);
                sent = Some(answered);
            }
            None => {}
        }
        body = json!({"MediaSources":row["MediaSources"]});
    } else if path.starts_with("/Items/") {
        body = row.clone();
    }
    let body = body.to_string();
    let _ = write!(
        socket,
        "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    drop(socket);
    if let Some(sent) = sent {
        let _ = sent.send(());
    }
}

fn pending_row(root: &Path) -> (Jellyfin, String, Arc<Mutex<Option<PlaybackInfo>>>) {
    let media = movie(root);
    let row = json!({"Id":ITEM,"Name":"Test film","Type":"Movie","MediaSources":[{
        "Id":CUT,"Protocol":"File","Container":"mkv","SupportsDirectPlay":true,
        "RunTimeTicks":20_000_000,"Size":media.len(),"MediaStreams":[
            {"Type":"Video","Index":0,"Codec":"ffv1"},
            {"Type":"Audio","Index":1,"Codec":"pcm_s16le","Language":"eng"},
            {"Type":"Audio","Index":2,"Codec":"pcm_s16le","Language":"rus"},
            {"Type":"Subtitle","Index":3,"Codec":"subrip","Language":"eng"},
            {"Type":"Subtitle","Index":4,"Codec":"subrip","Language":"rus"}
        ]
    }]});
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let next = Arc::new(Mutex::new(None));
    let responses = next.clone();
    // The real mpv cases run in isolated subprocesses. A waiting metadata request must
    // leave the origin free to serve the film bytes and all normal playback requests.
    thread::spawn(move || {
        let media = Arc::new(media);
        let row = Arc::new(row);
        for socket in listener.incoming() {
            let (media, row, responses) = (media.clone(), row.clone(), responses.clone());
            thread::spawn(move || respond(socket.unwrap(), &media, &row, &responses));
        }
    });
    let mut client = Jellyfin::default();
    let mut request = |body: Value| {
        let reply = client.request(body.to_string().as_bytes());
        assert!(reply["error"].is_null(), "{reply}");
        reply
    };
    request(json!({"action":"login","server":url,"username":"Tester","password":"fixture"}));
    request(
        json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":root},"private_session":false}),
    );
    request(json!({"action":"lookup","query":"Test"}));
    let details = request(json!({"action":"details","id":ITEM}));
    let revision = &details["versions"][0]["revision"];
    assert!(revision.is_string(), "{details}");
    let selected = request(json!({"action":"queuerow","id":ITEM,"version":CUT,
        "selection":{"revision":revision,"audio":2,"subtitle":4}}));
    let row = request(json!({"action":"queuerow","id":ITEM,"version":CUT}));
    let row = row["queueStream"].as_str().unwrap().to_owned();
    let tracks = jellyfin::row_tracks(selected["queueStream"].as_str().unwrap()).unwrap();
    *next.lock().unwrap() = Some(PlaybackInfo::Fail);
    assert!(!jellyfin::choose_row_tracks(&row, &tracks));
    assert!(jellyfin::cached_load_options(&row, None).is_empty());
    (client, row, next)
}

fn player(track_wait: Duration) -> Mpv {
    TEST_TRACK_WAIT.set(track_wait).unwrap();
    let options = [("vo", "null"), ("ao", "null"), ("pause", "yes")]
        .map(|(key, value)| (key.into(), value.into()));
    let mut mpv = Mpv::new_with_options("no", &options).unwrap();
    mpv.start_event_pump_without_audio_devices();
    mpv
}

fn load(mpv: &Mpv, row: &str) -> i64 {
    mpv.load_with_file_options(row, &[("aid", "1".into()), ("sid", "1".into())])
        .unwrap()
        .unwrap()
}

fn loaded(mpv: &Mpv, entry: i64, deadline: Instant) {
    loop {
        if mpv
            .take_lifecycle_events_with_entries()
            .into_iter()
            .any(|event| {
                matches!(event.event, MpvEvent::FileLoaded { .. })
                    && event.playlist_entry_id == Some(entry)
            })
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "entry {entry} did not load in time"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn assert_tracks(mpv: &Mpv, expected: i64) {
    let tracks = mpv.observed_tracks();
    for kind in [TrackKind::Audio, TrackKind::Subtitle] {
        let track = tracks
            .iter()
            .find(|track| track.kind == kind && track.selected);
        assert_eq!(
            track.map(|track| track.id),
            Some(expected),
            "{kind:?}: {tracks:?}"
        );
    }
}

fn hold(next: &Mutex<Option<PlaybackInfo>>) -> (Receiver<()>, Sender<()>, Receiver<()>) {
    let (entered, waiting) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (answered, sent) = mpsc::channel();
    *next.lock().unwrap() = Some(PlaybackInfo::Hold {
        entered,
        release: released,
        answered,
    });
    (waiting, release, sent)
}

#[test]
fn on_load_applies_recovered_audio_and_subtitle_choices() {
    if !enter_real_mpv_case(
        "jellyfin-hook-choices",
        concat!(
            module_path!(),
            "::on_load_applies_recovered_audio_and_subtitle_choices"
        )
        .split_once("::")
        .unwrap()
        .1,
    ) {
        return;
    }
    let root = unique_temp_dir("okp-jellyfin-hook");
    let (_client, row, _) = pending_row(root.path());
    let mpv = player(LONG_TRACK_WAIT);
    let entry = load(&mpv, &row);
    loaded(&mpv, entry, Instant::now() + TEST_TIMEOUT);
    assert_tracks(&mpv, 2);
}

#[test]
fn on_load_keeps_delivering_events_while_waiting() {
    if !enter_real_mpv_case(
        "jellyfin-hook-events",
        concat!(
            module_path!(),
            "::on_load_keeps_delivering_events_while_waiting"
        )
        .split_once("::")
        .unwrap()
        .1,
    ) {
        return;
    }
    let root = unique_temp_dir("okp-jellyfin-hook");
    let (_client, row, next) = pending_row(root.path());
    let mpv = player(LONG_TRACK_WAIT);
    let (waiting, release, answered) = hold(&next);
    let entry = load(&mpv, &row);
    waiting.recv_timeout(TEST_TIMEOUT).unwrap();

    let reply_deadline = Instant::now() + TEST_TIMEOUT;
    mpv.command_async_with_userdata(&["set", "pause", "yes"], 42)
        .unwrap();
    loop {
        let events = mpv.take_lifecycle_events_with_entries();
        assert!(!events.iter().any(|event| {
            matches!(event.event, MpvEvent::FileLoaded { .. })
                && event.playlist_entry_id == Some(entry)
        }));
        if events.into_iter().any(|event| {
            matches!(
                event.event,
                MpvEvent::CommandReply {
                    request_id: 42,
                    error: 0
                }
            )
        }) {
            break;
        }
        assert!(
            Instant::now() < reply_deadline,
            "event pump stalled during PlaybackInfo"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        Instant::now() < reply_deadline,
        "the command reply exceeded the test deadline"
    );
    release.send(()).unwrap();
    answered.recv_timeout(TEST_TIMEOUT).unwrap();
    loaded(&mpv, entry, Instant::now() + TEST_TIMEOUT);
    assert_tracks(&mpv, 2);
}

#[test]
fn on_load_times_out_before_jellyfin_replies() {
    if !enter_real_mpv_case(
        "jellyfin-hook-timeout",
        concat!(
            module_path!(),
            "::on_load_times_out_before_jellyfin_replies"
        )
        .split_once("::")
        .unwrap()
        .1,
    ) {
        return;
    }
    let root = unique_temp_dir("okp-jellyfin-hook");
    let (_client, row, next) = pending_row(root.path());
    let mpv = player(SHORT_TRACK_WAIT);
    let (waiting, release, answered) = hold(&next);
    let began = Instant::now();
    let deadline = began + TEST_TIMEOUT;
    let entry = load(&mpv, &row);
    waiting.recv_timeout(TEST_TIMEOUT).unwrap();
    loaded(&mpv, entry, deadline);
    assert!(began.elapsed() >= SHORT_TRACK_WAIT);
    assert!(
        Instant::now() < deadline,
        "the entry exceeded the test deadline"
    );
    assert_tracks(&mpv, 1);
    release.send(()).unwrap();
    answered.recv_timeout(TEST_TIMEOUT).unwrap();
}

#[test]
fn on_load_releases_a_replaced_entry_before_jellyfin_replies() {
    if !enter_real_mpv_case(
        "jellyfin-hook-replacement",
        concat!(
            module_path!(),
            "::on_load_releases_a_replaced_entry_before_jellyfin_replies"
        )
        .split_once("::")
        .unwrap()
        .1,
    ) {
        return;
    }
    let root = unique_temp_dir("okp-jellyfin-hook");
    let (_client, row, next) = pending_row(root.path());
    let mpv = player(LONG_TRACK_WAIT);
    let (waiting, release, answered) = hold(&next);
    let old = load(&mpv, &row);
    waiting.recv_timeout(TEST_TIMEOUT).unwrap();

    let deadline = Instant::now() + TEST_TIMEOUT;
    let new = load(&mpv, root.path().join("movie.mkv").to_str().unwrap());
    assert!(new > old);
    loaded(&mpv, new, deadline);
    assert!(
        Instant::now() < deadline,
        "the replacement exceeded the test deadline"
    );
    release.send(()).unwrap();
    answered.recv_timeout(TEST_TIMEOUT).unwrap();

    // The late answer specifies both second tracks. Give the pump several passes
    // to surface any selection change after the origin has sent that answer.
    let deadline = Instant::now() + Duration::from_millis(150);
    while Instant::now() < deadline {
        assert_tracks(&mpv, 1);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(jellyfin::names_tracks(&row), (false, false));
}
