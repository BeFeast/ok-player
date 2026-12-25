//! The C ABI as a shell uses it, with a separation service on loopback.
use super::*;
use crate::okp_string_free;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

const WAIT: Duration = Duration::from_secs(60);
const TOKEN: &str = "a-long-service-token-1234";

/// What the service does with a request for a job's status.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    Finishes,
    Runs,
    /// The connection breaks while the instrumental is sent.
    Breaks,
}

/// A separation service. It takes one kind of token and works on one job, number 7.
struct Service {
    address: String,
    calls: Arc<Mutex<Vec<String>>>,
    /// While set, an uploaded file gets no answer.
    hold: Arc<AtomicBool>,
}

impl Service {
    fn start(job: Job) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let hold = Arc::new(AtomicBool::new(false));
        let (seen, held) = (Arc::clone(&calls), Arc::clone(&hold));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, held) = (Arc::clone(&seen), Arc::clone(&held));
                thread::spawn(move || answer(stream, job, &seen, &held));
            }
        });
        Self {
            address,
            calls,
            hold,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn saw(&self, call: &str) -> bool {
        self.calls().iter().any(|seen| seen == call)
    }

    fn wait_for(&self, call: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.saw(call) {
            assert!(Instant::now() < deadline, "no {call}: {:?}", self.calls());
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn answer(
    mut stream: TcpStream,
    job: Job,
    seen: &Mutex<Vec<String>>,
    held: &AtomicBool,
) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let call = line.rsplit_once(' ')?.0.to_owned();
    let (mut length, mut allowed) = (0, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let Some((name, value)) = header.trim_end().split_once(": ") else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().ok()?;
        }
        allowed |= name.eq_ignore_ascii_case("authorization") && value == format!("Bearer {TOKEN}");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    seen.lock().unwrap().push(call.clone());
    let status = |status: &str| {
        format!(r#"{{"id":7,"job_token":"tok","status":"{status}","progress":40}}"#).into_bytes()
    };
    let (code, body) = match call.as_str() {
        _ if !allowed => (401, Vec::new()),
        "GET /me" => (200, br#"{"state":"machine_bearer"}"#.to_vec()),
        "POST /jobs/upload" => {
            while held.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            (200, status("separating"))
        }
        "GET /jobs/7/status" if job == Job::Runs => (200, status("separating")),
        "GET /jobs/7/status" => (200, status("completed")),
        "POST /jobs/7/cancel" => (200, b"{}".to_vec()),
        "GET /share/tok/karaoke.mp3" if job == Job::Breaks => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4000\r\n\r\nhalf");
            return None;
        }
        "GET /share/tok/karaoke.mp3" => (200, b"instrumental".to_vec()),
        "GET /share/tok/vocals.mp3" => (200, b"vocals".to_vec()),
        "GET /share/tok/lyrics.lrc" => (200, b"[00:01.00]One\n[00:02.00]Two\n".to_vec()),
        _ => (404, Vec::new()),
    };
    let head = format!(
        "HTTP/1.1 {code} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&body).ok()
}

struct Player {
    handle: *mut OkpKaraoke,
    dir: tempfile::TempDir,
}

impl Player {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for song in ["song.mp3", "other.mp3"] {
            fs::write(dir.path().join(song), song).unwrap();
        }
        let handle = Self::open(dir.path());
        Self { handle, dir }
    }

    fn open(dir: &Path) -> *mut OkpKaraoke {
        let directory = CString::new(dir.to_str().unwrap()).unwrap();
        let cache = CString::new(dir.join("cache").to_str().unwrap()).unwrap();
        let handle = unsafe { okp_karaoke_new(directory.as_ptr(), cache.as_ptr(), ptr::null()) };
        assert!(!handle.is_null());
        handle
    }

    /// A player with this service and token, and its song loaded.
    fn with(service: &Service, token: &str) -> Self {
        let player = Self::new();
        player.save_service(&service.address, token);
        player.play("song.mp3");
        player
    }

    fn restart(&mut self) {
        unsafe { okp_karaoke_free(self.handle) };
        self.handle = Self::open(self.dir.path());
    }

    fn ask_with(&self, request: &Value, tracks: Option<&Value>) -> Value {
        let request = CString::new(request.to_string()).unwrap();
        let tracks = tracks.map(|tracks| CString::new(tracks.to_string()).unwrap());
        let tracks = tracks
            .as_ref()
            .map_or(ptr::null(), |tracks| tracks.as_ptr());
        let reply = unsafe { okp_karaoke_request(self.handle, request.as_ptr(), tracks) };
        assert!(!reply.is_null(), "refused {request:?}");
        let value = serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
        unsafe { okp_string_free(reply) };
        value
    }

    fn ask(&self, request: Value) -> Value {
        self.ask_with(&request, None)
    }

    fn save_service(&self, url: &str, token: &str) -> Value {
        self.ask(
            json!({"op": "save_service", "service_url": url, "token": token,
            "remove_token": false}),
        )
    }

    fn path(&self, song: &str) -> String {
        self.dir.path().join(song).to_str().unwrap().to_owned()
    }

    fn play(&self, song: &str) -> Value {
        self.ask(json!({"op": "leave"}));
        self.ask(
            json!({"op": "observe", "path": self.path(song), "title": "Song",
            "private": false}),
        )
    }

    fn state(&self) -> String {
        let reply = self.ask(json!({"op": "poll"}));
        reply["view"]["state"].as_str().unwrap().to_owned()
    }

    fn wait_for(&self, state: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let reply = self.ask(json!({"op": "poll"}));
            if reply["view"]["state"] == state {
                return reply;
            }
            assert!(Instant::now() < deadline, "no {state}: {}", reply["view"]);
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn cached(&self, song: &str) -> bool {
        self.ask(json!({"op": "cached", "paths": [self.path(song)]}))["cached"][0] == true
    }

    /// Everything in the cache, by name.
    fn kept(&self) -> Vec<String> {
        fs::read_dir(self.dir.path().join("cache/karaoke"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { okp_karaoke_free(self.handle) };
    }
}

fn audio(id: i64, title: Option<&str>, selected: bool) -> Value {
    json!({"id": id, "type": "audio", "title": title, "external": title.is_some(),
        "selected": selected, "codec": "mp3"})
}

#[test]
fn a_song_is_made_and_the_engine_plays_it_with_the_voice_at_the_chosen_level() {
    let service = Service::start(Job::Finishes);
    let player = Player::with(&service, TOKEN);
    let reply = player.ask(json!({"op": "poll"}));
    assert_eq!(reply["view"]["state"], "idle");
    assert!(service.calls().is_empty(), "nothing is sent before Start");

    let started = player.ask(json!({"op": "start"}));
    assert_eq!(started["pending"], true, "the shell has to poll");
    let ready = player.wait_for("ready");

    assert_eq!(ready["view"]["mode"], "instrumental");
    assert_eq!(ready["pending"], true, "the engine has yet to switch");
    let lyrics = ready["lyrics_file"].as_str().unwrap();
    assert!(fs::read_to_string(lyrics).unwrap().contains("Two"));
    let poll = json!({"op": "poll"});
    let song = json!([audio(1, None, true), {"id": 1, "type": "video", "selected": true}]);
    let reply = player.ask_with(&poll, Some(&song));
    let add = reply["commands"][0].as_array().unwrap();
    assert_eq!(
        (&add[0], &add[2], &add[3]),
        (
            &json!("audio-add"),
            &json!("select"),
            &json!("Karaoke instrumental")
        )
    );
    assert_eq!(fs::read(add[1].as_str().unwrap()).unwrap(), b"instrumental");

    let one = json!([
        audio(1, None, false),
        audio(2, Some("Karaoke instrumental"), true)
    ]);
    let level = json!({"op": "set_vocal_level", "level": 35});
    let reply = player.ask_with(&level, Some(&one));
    assert_eq!(reply["commands"][0][3], "Karaoke vocals");
    let both = json!([
        audio(1, None, false),
        audio(2, Some("Karaoke instrumental"), true),
        audio(3, Some("Karaoke vocals"), false)
    ]);
    let reply = player.ask_with(&poll, Some(&both));
    assert_eq!(
        reply["commands"],
        json!([[
            "set",
            "file-local-options/lavfi-complex",
            "[aid3]volume=0.35[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]"
        ]])
    );
    assert_eq!(reply["pending"], false);
    let original = json!({"op": "set_mode", "mode": "original"});
    let reply = player.ask_with(&original, Some(&both));
    assert_eq!(reply["commands"][0][2], "[aid1]anull[ao]");
}

#[test]
fn the_second_time_a_song_comes_from_the_cache_even_in_a_private_session() {
    let service = Service::start(Job::Finishes);
    let mut player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "start"}));
    player.wait_for("ready");
    player.ask(json!({"op": "set_vocal_level", "level": 60}));
    assert!(player.cached("song.mp3"));
    assert!(!player.cached("other.mp3"));
    let calls = service.calls().len();

    player.restart();
    player.play("song.mp3");
    player.ask(json!({"op": "private", "private": true}));
    player.ask(json!({"op": "start"}));

    let ready = player.wait_for("ready");
    assert_eq!(ready["view"]["vocal_level"], 60, "kept from the last start");
    player.play("other.mp3");
    player.ask(json!({"op": "private", "private": true}));
    player.ask(json!({"op": "start"}));
    player.wait_for("failed");
    assert_eq!(service.calls().len(), calls);
}

#[test]
fn a_song_that_opens_in_a_private_session_is_not_sent() {
    let service = Service::start(Job::Finishes);
    let player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "private", "private": true}));

    player.ask(json!({"op": "leave"}));
    let opened = player.ask(
        json!({"op": "observe", "path": player.path("other.mp3"), "title": "Song",
        "private": true}),
    );
    assert_eq!(opened["view"]["private_session"], true);

    player.ask(json!({"op": "start"}));
    player.wait_for("failed");
    assert!(!service.saw("POST /jobs/upload"), "{:?}", service.calls());
}

#[test]
fn a_damaged_settings_file_is_copied_before_the_service_is_saved() {
    let mut player = Player::new();
    let file = player.dir.path().join(SETTINGS);
    fs::write(&file, "{ half").unwrap();
    player.restart();
    let reply = player.save_service("http://karaoke.example.test", TOKEN);
    assert_eq!(reply["refused"], false, "{reply}");
    let saved = SettingsStore::open_at(file);
    assert_eq!(saved.karaoke_service_token().as_deref(), Some(TOKEN));
    let copies = fs::read_dir(player.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".unreadable-"))
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(copies, ["{ half"]);
}

#[test]
fn a_service_that_could_not_be_read_is_not_replaced_by_an_empty_form() {
    let mut player = Player::new();
    let file = player.dir.path().join(SETTINGS);
    fs::create_dir(&file).unwrap();
    player.restart();
    fs::remove_dir(&file).unwrap();
    let saved = r#"{"version":2,"lyrics":{"karaoke_service_url":"http://karaoke.example.test"}}"#;
    fs::write(&file, saved).unwrap();
    let reply = player.save_service("", "");
    assert_eq!(reply["refused"], true, "{reply}");
    assert_eq!(fs::read_to_string(&file).unwrap(), saved);
}

#[test]
fn without_a_service_the_viewer_is_told_where_to_name_one() {
    let player = Player::new();
    let reply = player.play("song.mp3");
    assert_eq!(reply["view"]["configured"], false);
    assert!(
        reply["view"]["detail"]
            .as_str()
            .unwrap()
            .contains("Settings")
    );

    player.ask(json!({"op": "start"}));

    let failed = player.wait_for("failed");
    assert_eq!(failed["view"]["message"], "Karaoke service is not set up");
    assert!(
        failed["view"]["detail"]
            .as_str()
            .unwrap()
            .contains("Settings")
    );
}

#[test]
fn a_job_ends_on_the_service_when_the_viewer_or_the_player_moves_on() {
    for end in [
        json!({"op": "cancel"}),
        json!({"op": "leave"}),
        json!({"op": "private", "private": true}),
        json!({"op": "close", "limit_ms": 30_000}),
    ] {
        let service = Service::start(Job::Runs);
        let player = Player::with(&service, TOKEN);
        player.ask(json!({"op": "start"}));
        player.wait_for("processing");

        player.ask(end.clone());

        if end["op"] == "close" {
            assert!(service.saw("POST /jobs/7/cancel"), "close waits for it");
        }
        service.wait_for("POST /jobs/7/cancel");
        let state = player.state();
        assert!(
            ["cancelled", "unavailable"].contains(&state.as_str()),
            "{end}: {state}"
        );
        assert!(player.kept().is_empty(), "{end}: {:?}", player.kept());
    }
}

#[test]
fn a_job_made_while_the_viewer_cancels_is_stopped_too() {
    let service = Service::start(Job::Runs);
    service.hold.store(true, Ordering::Release);
    let player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "start"}));
    service.wait_for("POST /jobs/upload"); // the whole file has arrived, but no answer

    player.ask(json!({"op": "cancel"}));
    assert_eq!(player.state(), "cancelled");
    service.hold.store(false, Ordering::Release);

    service.wait_for("POST /jobs/7/cancel");
}

#[test]
fn another_song_never_gets_the_karaoke_of_the_one_before() {
    let service = Service::start(Job::Finishes);
    service.hold.store(true, Ordering::Release);
    let player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "start"}));
    service.wait_for("POST /jobs/upload");

    player.play("other.mp3");
    service.hold.store(false, Ordering::Release);
    player.ask(json!({"op": "close", "limit_ms": 30_000}));

    let tracks = json!([audio(1, None, true)]);
    let reply = player.ask_with(&json!({"op": "poll"}), Some(&tracks));
    assert_eq!(reply["view"]["state"], "idle");
    assert_eq!(
        reply["view"]["source"]["location"],
        player.path("other.mp3")
    );
    assert_eq!(reply["commands"], json!([]));
    assert!(player.kept().is_empty());
}

#[test]
fn a_broken_connection_and_a_wrong_token_leave_nothing_and_can_be_tried_again() {
    for (job, token, message) in [
        (Job::Breaks, TOKEN, "Karaoke service is unreachable"),
        (Job::Finishes, "wrong", "Karaoke service refused access"),
    ] {
        let service = Service::start(job);
        let player = Player::with(&service, token);
        player.ask(json!({"op": "start"}));

        let failed = player.wait_for("failed");

        assert_eq!(failed["view"]["message"], message);
        assert_eq!(failed["view"]["can_start"], true);
        assert!(player.kept().is_empty(), "{:?}", player.kept());
        assert!(!player.cached("song.mp3"));
    }
}

#[test]
fn the_service_is_saved_and_tested_and_the_token_never_comes_back() {
    let service = Service::start(Job::Runs);
    let mut player = Player::new();
    let refused = player.save_service("example.test", TOKEN);
    assert_eq!(refused["refused"], true);
    assert!(refused["notice"].as_str().unwrap().contains("http"));
    assert_eq!(refused["service"]["has_token"], false);
    player.save_service(&service.address, TOKEN);

    player.restart();
    let saved = player.ask(json!({"op": "test_connection"}));
    assert_eq!(saved["service"]["service_url"], service.address.as_str());
    assert_eq!(saved["service"]["token_hint"], "••••1234");
    assert!(!saved.to_string().contains(TOKEN));
    let deadline = Instant::now() + WAIT;
    loop {
        let reply = player.ask(json!({"op": "poll"}));
        if reply["pending"] == false {
            assert_eq!(reply["service"]["connection"], "connected");
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(service.calls(), ["GET /me"]);

    let gone = player.ask(json!({"op": "save_service", "service_url": service.address,
        "token": null, "remove_token": true}));
    assert_eq!(gone["service"]["has_token"], false);
    let file = fs::read_to_string(player.dir.path().join(SETTINGS)).unwrap();
    assert!(!file.contains(TOKEN));
}

#[test]
fn clearing_the_cache_keeps_the_song_that_plays() {
    let service = Service::start(Job::Finishes);
    let player = Player::with(&service, TOKEN);
    for song in ["song.mp3", "other.mp3"] {
        player.play(song);
        player.ask(json!({"op": "start"}));
        player.wait_for("ready");
    }

    let reply = player.ask(json!({"op": "clear_cache"}));

    assert!(
        reply["notice"]
            .as_str()
            .unwrap()
            .starts_with("Karaoke of 1 song removed.")
    );
    assert!(!player.cached("song.mp3"));
    assert!(player.cached("other.mp3"));
    player.ask(json!({"op": "leave"}));
    player.ask(json!({"op": "clear_cache"}));
    assert!(player.kept().is_empty());
}

#[test]
fn clearing_the_cache_keeps_a_song_that_was_finished_a_moment_ago() {
    let service = Service::start(Job::Finishes);
    let player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "start"}));
    // The worker has put the song into the cache, and nobody has asked since.
    let deadline = Instant::now() + WAIT;
    while !player.kept().iter().any(|name| !name.starts_with('.')) {
        assert!(Instant::now() < deadline, "nothing in the cache");
        thread::sleep(Duration::from_millis(10));
    }

    player.ask(json!({"op": "clear_cache"}));

    player.wait_for("ready");
    assert_eq!(player.kept().len(), 1, "what is ready to play is there");
}

#[test]
fn an_engine_that_cannot_mix_goes_back_to_the_bare_instrumental() {
    let service = Service::start(Job::Finishes);
    let player = Player::with(&service, TOKEN);
    player.ask(json!({"op": "set_vocal_level", "level": 50}));
    player.ask(json!({"op": "start"}));
    player.wait_for("ready");
    let tracks = json!([
        audio(1, None, false),
        audio(2, Some("Karaoke instrumental"), true),
        audio(3, Some("Karaoke vocals"), false)
    ]);
    let reply = player.ask_with(&json!({"op": "poll"}), Some(&tracks));
    assert_eq!(reply["commands"][0][1], "file-local-options/lavfi-complex");

    player.ask(json!({"op": "engine_log", "line": "ffmpeg/audio: Header missing"}));
    let still = player.ask(json!({"op": "poll"}));
    assert_eq!(still["view"]["can_blend"], true);
    player.ask(json!({"op": "engine_log", "line": "ffmpeg: No such filter: 'amix'"}));

    let reply = player.ask_with(&json!({"op": "poll"}), Some(&tracks));
    assert_eq!(reply["view"]["can_blend"], false);
    assert!(reply["view"]["blend_note"].is_string());
    assert_eq!(
        reply["commands"],
        json!([]),
        "the instrumental plays already"
    );
}

#[test]
fn invalid_input_is_refused() {
    unsafe {
        assert!(okp_karaoke_new(ptr::null(), c"/cache".as_ptr(), ptr::null()).is_null());
        assert!(okp_karaoke_new(c"/data".as_ptr(), c"".as_ptr(), ptr::null()).is_null());
        assert!(okp_karaoke_request(ptr::null(), c"{}".as_ptr(), ptr::null()).is_null());
        okp_karaoke_free(ptr::null_mut());
    }
    let player = Player::new();
    for request in [c"", c"{}", c"{\"op\":\"delete\"}"] {
        let reply = unsafe { okp_karaoke_request(player.handle, request.as_ptr(), ptr::null()) };
        assert!(reply.is_null());
    }
}
