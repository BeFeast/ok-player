//! The real server over loopback, with the media clients' own loopback fixtures.
use super::*;
use crate::jellyfin::tests::serve_with_hook;
use crate::youtube_browse::YoutubeBrowseClient;
use crate::youtube_browse::tests as youtube;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod local;
pub(super) mod secure;
mod users;

pub(super) const CLIENT: &str = "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01";
pub(super) const OTHER: &str = "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c02";

#[derive(Default)]
pub(super) struct Shell {
    state: Mutex<HostState>,
    commands: Mutex<Vec<Command>>,
    plays: Mutex<Vec<PlayRequest>>,
    prompts: Mutex<Vec<PairingPrompt>>,
    hidden: Mutex<Vec<String>>,
    pub(super) private: AtomicBool,
    /// Showing a code panics.
    broken: AtomicBool,
    /// Offered to phones besides the usual ones.
    offered: Mutex<Vec<Ipv4Addr>>,
    jellyfin: Mutex<Option<Arc<Mutex<Jellyfin>>>>,
    youtube: Mutex<YoutubeAccount>,
    features: Mutex<HostFeatures>,
    joined: Mutex<Vec<JoinedUser>>,
    wanted: Mutex<Vec<UseUser>>,
}

impl Shell {
    pub(super) fn offer(&self, address: Ipv4Addr) {
        self.offered.lock().unwrap().push(address);
    }
}

impl RemoteHost for Shell {
    fn join_user(&self, user: JoinedUser) {
        self.joined.lock().unwrap().push(user);
    }
    fn use_user(&self, wanted: UseUser) {
        self.wanted.lock().unwrap().push(wanted);
    }
    fn player(&self) -> PlayerInfo {
        PlayerInfo {
            name: "Desk".into(),
            platform: "linux".into(),
            version: "1.2.3".into(),
        }
    }
    fn addresses(&self) -> Vec<Ipv4Addr> {
        ["127.0.0.1", "192.168.7.9", "100.64.0.10", "203.0.113.5"]
            .map(|address| address.parse().unwrap())
            .into_iter()
            .chain(self.offered.lock().unwrap().iter().copied())
            .collect()
    }
    fn private_session(&self) -> bool {
        self.private.load(Ordering::Acquire)
    }
    fn state(&self) -> HostState {
        self.state.lock().unwrap().clone()
    }
    fn command(&self, command: Command) {
        self.commands.lock().unwrap().push(command);
        let mut state = self.state.lock().unwrap();
        match command {
            Command::Pause => state.status = PlaybackStatus::Paused,
            Command::Play => state.status = PlaybackStatus::Playing,
            Command::Seek(seconds) => state.position = seconds,
            Command::Volume(level) => state.volume = level,
            Command::Mute(muted) => state.muted = muted,
            _ => {}
        }
    }
    fn play(&self, request: PlayRequest) {
        self.plays.lock().unwrap().push(request);
    }
    fn show_pairing(&self, prompt: PairingPrompt) {
        assert!(!self.broken.load(Ordering::Acquire), "the shell is broken");
        self.prompts.lock().unwrap().push(prompt);
    }
    fn hide_pairing(&self, pairing_id: &str) {
        self.hidden.lock().unwrap().push(pairing_id.to_owned());
    }
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        self.jellyfin.lock().unwrap().clone()
    }
    fn youtube_account(&self) -> YoutubeAccount {
        self.youtube.lock().unwrap().clone()
    }
    fn features(&self) -> HostFeatures {
        *self.features.lock().unwrap()
    }
}

pub(super) struct Player {
    shell: Arc<Shell>,
    profile: Arc<RemoteProfile>,
    pub(super) server: RemoteServer,
    seconds: Arc<AtomicU64>,
    /// Who got which token.
    phones: Mutex<Vec<(String, String)>>,
    /// The last request to pair.
    asked: Mutex<Option<secure::Asked>>,
    directory: tempfile::TempDir,
}

#[derive(Debug, PartialEq)]
pub(super) struct Answer {
    pub(super) status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn code(&self) -> String {
        self.json()["error"]["code"].as_str().unwrap().to_owned()
    }
}

fn exchange(port: u16, request: &[u8]) -> Option<Answer> {
    exchange_at(Ipv4Addr::LOCALHOST, port, request)
}

fn exchange_at(address: Ipv4Addr, port: u16, request: &[u8]) -> Option<Answer> {
    let mut stream = TcpStream::connect((address, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let _ = stream.write_all(request);
    let mut bytes = Vec::new();
    let _ = stream.read_to_end(&mut bytes);
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Option<Answer> {
    let end = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    Some(Answer {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        head,
        body: bytes[end + 4..].to_vec(),
    })
}

impl Player {
    pub(super) fn start() -> Self {
        Self::with(YoutubeBrowseClient::default())
    }

    fn with(youtube: YoutubeBrowseClient) -> Self {
        Self::on(Ipv4Addr::LOCALHOST, youtube)
    }

    fn on(address: Ipv4Addr, youtube: YoutubeBrowseClient) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let profile = Arc::new(RemoteProfile::open(directory.path()).unwrap());
        let shell = Arc::new(Shell::default());
        let seconds = Arc::new(AtomicU64::new(0));
        let clock = Arc::clone(&seconds);
        let server = RemoteServer::start(
            Arc::clone(&shell) as Arc<dyn RemoteHost>,
            Arc::clone(&profile),
            RemoteOptions {
                address,
                port: 0,
                youtube,
                clock: Arc::new(move || Duration::from_secs(clock.load(Ordering::Acquire))),
            },
        )
        .unwrap();
        Self {
            shell,
            profile,
            server,
            seconds,
            phones: Mutex::default(),
            asked: Mutex::default(),
            directory,
        }
    }

    fn at(&self, seconds: u64) {
        self.seconds.store(seconds, Ordering::Release);
    }

    /// The header line of the phone that has this token, or nothing without one.
    fn authorization(&self, token: &str, method: &str, target: &str, body: &str) -> String {
        if token.is_empty() {
            return String::new();
        }
        let info = "GET /v1/info HTTP/1.1\r\nHost: okplayer.local\r\n\r\n";
        let info = self.send(info).json();
        let phones = self.phones.lock().unwrap();
        let phone = phones.iter().find(|(known, _)| known == token);
        let phone = phone.map_or(CLIENT, |(_, phone)| phone);
        let value = phone_authorization(&info, phone, token, method, target, body.as_bytes());
        format!("Authorization: {value}\r\n")
    }

    /// An address that never signed has four places, and the server takes one back only
    /// after its answer was read. The next request can come first, so it waits here like
    /// a person would. A busy server reads nothing, so nothing is done twice.
    fn send(&self, request: &str) -> Answer {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match exchange(self.server.port(), request.as_bytes()) {
                Some(answer) if answer.status != 503 || answer.code() != "busy" => return answer,
                _ => assert!(Instant::now() < end, "no place for {request}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn get(&self, target: &str, token: &str) -> Answer {
        let auth = self.authorization(token, "GET", target, "");
        self.send(&format!(
            "GET {target} HTTP/1.1\r\nHost: okplayer.local\r\n{auth}\r\n"
        ))
    }

    fn post(&self, target: &str, token: &str, body: &Value) -> Answer {
        let body = body.to_string();
        let auth = self.authorization(token, "POST", target, &body);
        let request = format!(
            "POST {target} HTTP/1.1\r\nHost: okplayer.local\r\n{auth}Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        self.send(&request)
    }

    pub(super) fn prompt(&self) -> PairingPrompt {
        self.shell.prompts.lock().unwrap().last().unwrap().clone()
    }

    pub(super) fn hidden(&self) -> Vec<String> {
        self.shell.hidden.lock().unwrap().clone()
    }

    /// The token of a phone that paired by version 1, when players still did that.
    fn pair(&self, client: &str) -> String {
        let token = format!("the-token-of-{client}");
        self.profile.add(client, "Phone", &token).unwrap();
        let known = (token.clone(), client.to_owned());
        self.phones.lock().unwrap().push(known);
        token
    }
}

#[test]
fn every_check_of_the_contract_refuses_with_its_own_code() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    let port = player.server.port();
    let refused = |request: String| {
        let answer = exchange(port, request.as_bytes()).unwrap();
        (answer.status, answer.code())
    };
    let sign = |target| player.authorization(&token, "GET", target, "");
    let (auth, command, nothing) = (sign("/v1/state"), sign("/v1/command"), sign("/v1/nothing"));
    for (request, status, code) in [
        (
            format!("GET /v1/state HTTP/1.1\r\nHost: okplayer.local\r\nOrigin: null\r\n{auth}\r\n"),
            403,
            "origin",
        ),
        (
            "GET /v1/info HTTP/1.1\r\nHost: okplayer.local\r\nOrigin: http://192.168.1.1\r\n\r\n"
                .into(),
            403,
            "origin",
        ),
        (
            format!("GET /v1/state HTTP/1.1\r\nHost: player.example.com\r\n{auth}\r\n"),
            403,
            "host",
        ),
        (format!("GET /v1/state HTTP/1.1\r\n{auth}\r\n"), 403, "host"),
        (
            format!(
                "POST /v1/command HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
            ),
            415,
            "content_type",
        ),
        (
            format!(
                "POST /v1/command HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Length: 2\r\n\r\n{{}}"
            ),
            415,
            "content_type",
        ),
        (
            "GET /v1/state HTTP/1.1\r\nHost: localhost\r\n\r\n".into(),
            401,
            "unpaired",
        ),
        (
            "GET /v1/nothing HTTP/1.1\r\nHost: localhost\r\n\r\n".into(),
            401,
            "unpaired",
        ),
        (
            "GET /v1/browse HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer nope\r\n\r\n"
                .into(),
            401,
            "unpaired",
        ),
        // The right token, but sent instead of a signature.
        (
            format!(
                "GET /v1/state HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\r\n"
            ),
            401,
            "unpaired",
        ),
        (
            format!(
                "POST /v1/command HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
            ),
            411,
            "length_required",
        ),
        (
            format!(
                "POST /v1/command HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\n\r\n"
            ),
            411,
            "length_required",
        ),
        (
            format!(
                "POST /v1/command HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: 65536\r\n\r\n"
            ),
            413,
            "too_large",
        ),
        (
            format!(
                "GET /v1/state HTTP/1.1\r\nHost: localhost\r\nX: {}\r\n\r\n",
                "a".repeat(70_000)
            ),
            413,
            "too_large",
        ),
        (
            format!("GET /v1/state HTTP/1.1\r\nHost: localhost\r\nHost: localhost\r\n{auth}\r\n"),
            400,
            "bad_request",
        ),
        ("nonsense\r\n\r\n".into(), 400, "bad_request"),
        (
            format!("GET /v1/command HTTP/1.1\r\nHost: localhost\r\n{command}\r\n"),
            405,
            "method",
        ),
        (
            format!("GET /v1/nothing HTTP/1.1\r\nHost: localhost\r\n{nothing}\r\n"),
            404,
            "not_found",
        ),
    ] {
        assert_eq!(refused(request), (status, code.to_owned()));
    }
    let fine = player.get("/v1/state", &token);
    assert_eq!(fine.status, 200);
    assert!(!fine.head.to_ascii_lowercase().contains("access-control"));
}

#[test]
fn a_signed_request_proves_the_phone_without_its_token() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::Digest;
    let player = Player::start();
    let token = player.pair(CLIENT);
    player.at(500);
    let info = player.get("/v1/info", "").json();
    assert_eq!(info["session"]["now"], 500);
    let sign = |token: &str, nonce: &str, at: u64, method: &str, target: &str, body: &str| {
        let text = format!(
            "okplayer-1\n{}\n{}\n{at}\n{nonce}\n{method}\n{target}\n{}",
            info["id"].as_str().unwrap(),
            info["session"]["id"].as_str().unwrap(),
            crate::sha256sums::sha256_hex(body.as_bytes()),
        );
        let mac = signed::hmac(&sha2::Sha256::digest(token.as_bytes()), text.as_bytes());
        format!(
            "OKPlayer {CLIENT}.{}.{at}.{nonce}.{}",
            info["session"]["id"].as_str().unwrap(),
            URL_SAFE_NO_PAD.encode(mac)
        )
    };
    let send = |header: &str, method: &str, target: &str, body: &str| {
        let kind = if method == "POST" {
            format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            )
        } else {
            String::new()
        };
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: okplayer.local\r\nAuthorization: {header}\r\n{kind}\r\n{body}"
        );
        let answer = exchange(player.server.port(), request.as_bytes()).unwrap();
        let code = answer.json()["error"]["code"].clone();
        (answer.status, code)
    };
    let fine = (200, Value::Null);
    let refused = |code: &str| (401, json!(code));

    let state = sign(&token, "nonce-nonce-0001", 500, "GET", "/v1/state", "");
    assert_eq!(send(&state, "GET", "/v1/state", ""), fine);
    // Whoever recorded it can neither repeat it nor use it for anything else.
    assert_eq!(send(&state, "GET", "/v1/state", ""), refused("stale"));
    assert_eq!(send(&state, "GET", "/v1/browse", ""), refused("unpaired"));
    let quiet = r#"{"id":"a","action":"volume","value":5}"#;
    let loud = r#"{"id":"a","action":"volume","value":9}"#;
    let command = sign(
        &token,
        "nonce-nonce-0002",
        500,
        "POST",
        "/v1/command",
        quiet,
    );
    assert_eq!(
        send(&command, "POST", "/v1/command", loud),
        refused("unpaired")
    );
    assert_eq!(send(&command, "POST", "/v1/command", quiet), fine);
    let old = sign(&token, "nonce-nonce-0003", 469, "GET", "/v1/state", "");
    assert_eq!(send(&old, "GET", "/v1/state", ""), refused("stale"));
    let foreign = sign("guess", "nonce-nonce-0004", 500, "GET", "/v1/state", "");
    assert_eq!(send(&foreign, "GET", "/v1/state", ""), refused("unpaired"));
    // Signed for another method, another query or another player.
    let get = sign(&token, "nonce-nonce-0006", 500, "GET", "/v1/command", "");
    assert_eq!(send(&get, "POST", "/v1/command", ""), refused("unpaired"));
    let (one, two) = ("/v1/search?source=x&q=a", "/v1/search?source=x&q=b");
    let search = sign(&token, "nonce-nonce-0007", 500, "GET", one, "");
    assert_eq!(send(&search, "GET", two, ""), refused("unpaired"));
    let mut other = info.clone();
    other["id"] = json!(OTHER);
    let other = phone_authorization(&other, CLIENT, &token, "GET", "/v1/state", b"");
    assert_eq!(send(&other, "GET", "/v1/state", ""), refused("unpaired"));
    // A removed phone is out, whatever it signs.
    assert!(player.profile.remove(CLIENT).unwrap());
    let late = sign(&token, "nonce-nonce-0005", 500, "GET", "/v1/state", "");
    assert_eq!(send(&late, "GET", "/v1/state", ""), refused("unpaired"));
}

#[test]
fn a_command_runs_once_and_the_reply_already_shows_it() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    *player.shell.state.lock().unwrap() = HostState {
        status: PlaybackStatus::Playing,
        title: Some("okpjellyfin://secret/stream".into()),
        media: Some("https://user:secret@example.com/a.mkv".into()),
        position: 10.0,
        duration: Some(100.0),
        volume: 80.0,
        can_seek: true,
        ..HostState::default()
    };
    let first = player.get("/v1/state", &token).json();
    assert_eq!(first["item"]["title"], "Network stream");
    assert!(!first.to_string().contains("secret"));
    // A stream without a name goes by the end of its link in the player.
    for (link, title, shown) in [
        (
            "https://example.com/live?token=secret",
            "live?token=secret",
            "Network stream",
        ),
        (
            "https://example.com/live?secret",
            "live?secret",
            "Network stream",
        ),
        (
            "https://example.com/live?token=secret",
            "Where are we?",
            "Where are we?",
        ),
    ] {
        {
            let mut state = player.shell.state.lock().unwrap();
            state.media = Some(link.into());
            state.title = Some(title.into());
        }
        let state = player.get("/v1/state", &token).json();
        assert_eq!(state["item"]["title"], shown);
    }
    let send = |id: &str, action: &str, value: Value| {
        player.post(
            "/v1/command",
            &token,
            &json!({"id":id,"action":action,"value":value}),
        )
    };
    let paused = send("one", "pause", Value::Null).json();
    assert_eq!(paused["status"], "paused");
    assert!(paused["revision"].as_u64() > first["revision"].as_u64());
    let again = send("one", "pause", Value::Null);
    assert_eq!((again.status, again.json()), (200, paused.clone()));
    assert_eq!(send("two", "seek", json!(63.5)).json()["position"], 63.5);
    assert_eq!(send("three", "volume", json!(30)).json()["volume"], 30);
    assert_eq!(send("four", "mute", json!(true)).json()["muted"], true);
    assert_eq!(
        *player.shell.commands.lock().unwrap(),
        [
            Command::Pause,
            Command::Seek(63.5),
            Command::Volume(30.0),
            Command::Mute(true)
        ]
    );
    for (action, value) in [
        ("volume", json!(101)),
        ("volume", Value::Null),
        ("seek", json!(-1)),
        ("mute", json!("yes")),
        ("explode", Value::Null),
    ] {
        assert_eq!(send("bad", action, value).status, 400, "{action}");
    }
    // The clock of the film alone is not a change.
    let before = player.get("/v1/state", &token).json();
    player.shell.state.lock().unwrap().position = 64.0;
    let after = player.get("/v1/state", &token).json();
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(after["position"], 64.0);
}

#[test]
fn a_private_session_answers_nobody_and_closing_cuts_everyone() {
    let mut player = Player::start();
    let port = player.server.port();
    let info = b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\n\r\n";
    player.shell.private.store(true, Ordering::Release);
    assert!(exchange(port, info).is_none());
    player.shell.private.store(false, Ordering::Release);
    assert_eq!(exchange(port, info).unwrap().status, 200);

    player.ask(CLIENT);
    let mut silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    silent.write_all(b"GET /v1").unwrap();
    // Wait until the silent one is being served, or closing proves nothing.
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    player.server.close();
    assert_eq!(player.shell.hidden.lock().unwrap().len(), 1);
    assert_eq!(silent.read(&mut [0; 8]).unwrap_or(0), 0);
    // Dropping the player waits for whoever is still being served.
    let closed = started.elapsed();
    okp_test_fixtures::assert_port_closes((Ipv4Addr::LOCALHOST, port));
    // Windows alone takes two seconds to say that nobody listens, so that does not count.
    let started = Instant::now();
    drop(player);
    let dropped = started.elapsed();
    assert!(
        closed + dropped < Duration::from_secs(5),
        "{closed:?} and {dropped:?}"
    );
}

#[test]
fn silent_connections_cannot_take_unlimited_places() {
    let player = Player::start();
    let port = player.server.port();
    let held: Vec<_> = (0..4)
        .map(|_| {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream.write_all(b"G").unwrap();
            stream
        })
        .collect();
    // Connections are let in one by one, so the four have their places by now.
    let info = b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\n\r\n";
    assert_eq!(exchange(port, info).unwrap().code(), "busy");
    for stream in held {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let end = Instant::now() + Duration::from_secs(10);
    while exchange(port, info).is_none_or(|answer| answer.status != 200) {
        assert!(Instant::now() < end, "places were not given back");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_phone_that_signed_once_gets_more_places_than_a_stranger() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    assert_eq!(player.get("/v1/state", &token).status, 200);
    let _held: Vec<_> = (0..6)
        .map(|_| {
            let mut stream =
                TcpStream::connect((Ipv4Addr::LOCALHOST, player.server.port())).unwrap();
            stream.write_all(b"G").unwrap();
            stream
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(player.get("/v1/info", "").status, 200);
}

/// This computer's address on its network. Nothing is sent to find it.
#[cfg(target_os = "linux")]
fn network_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(own) if address_kind(own).is_some() => Some(own),
        _ => None,
    }
}

/// Through the real network address. Only on Linux, where no firewall asks the person at the
/// computer about it; `only_an_address_the_player_offers_gets_an_answer` has the rule everywhere.
#[cfg(target_os = "linux")]
#[test]
fn an_address_the_player_does_not_offer_gets_no_answer() {
    let Some(own) = network_address() else {
        eprintln!("skipped: this computer has no private network address");
        return;
    };
    let player = Player::on(Ipv4Addr::UNSPECIFIED, YoutubeBrowseClient::default());
    let port = player.server.port();
    let info = b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\n\r\n";
    assert!(exchange_at(own, port, info).is_none());
    player.shell.offer(own);
    assert_eq!(exchange_at(own, port, info).unwrap().status, 200);
}

#[test]
fn a_taken_port_falls_back_to_a_free_one() {
    let first = Player::start();
    let directory = tempfile::tempdir().unwrap();
    let second = RemoteServer::start(
        Arc::new(Shell::default()),
        Arc::new(RemoteProfile::open(directory.path()).unwrap()),
        RemoteOptions {
            address: Ipv4Addr::LOCALHOST,
            port: first.server.port(),
            ..RemoteOptions::default()
        },
    )
    .unwrap();
    assert_ne!(second.port(), first.server.port());
    let info = b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\n\r\n";
    assert_eq!(exchange(second.port(), info).unwrap().status, 200);
}

#[test]
fn the_cover_of_what_plays_arrives_as_a_small_jpeg_without_its_path() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    let directory = tempfile::tempdir().unwrap();
    let cover = directory.path().join("cover.png");
    image::RgbImage::new(1200, 900).save(&cover).unwrap();
    *player.shell.state.lock().unwrap() = HostState {
        status: PlaybackStatus::Playing,
        title: Some("Film".into()),
        artwork: Some(cover),
        ..HostState::default()
    };
    let link = player.get("/v1/state", &token).json()["item"]["artwork"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!link.contains("cover"));
    let picture = player.get(&link, &token);
    assert!(picture.head.contains("Content-Type: image/jpeg"));
    let decoded =
        image::load_from_memory_with_format(&picture.body, image::ImageFormat::Jpeg).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (640, 480));
    // Another file is not reachable by any id once it no longer plays.
    player.shell.state.lock().unwrap().artwork = None;
    assert_eq!(player.get(&link, &token).status, 404);
}

// ---- Jellyfin --------------------------------------------------------------

fn hex(n: u128) -> String {
    format!("{n:032x}")
}

fn page(rows: Vec<Value>, total: usize) -> (u16, Vec<u8>, &'static str) {
    let page = json!({"Items":rows,"TotalRecordCount":total});
    (200, page.to_string().into_bytes(), "")
}

fn root(n: u128, name: &str, collection: &str) -> Value {
    json!({"Id":hex(n),"Name":name,"Type":"CollectionFolder","CollectionType":collection})
}

fn row(parent: u128, n: u128, name: &str, kind: &str) -> Value {
    json!({"Id":hex(n),"ParentId":hex(parent),"Name":name,"Type":kind,"RunTimeTicks":60_000_000_000_u64})
}

type Replies = Vec<(u16, Vec<u8>, &'static str)>;
type Calls = std::thread::JoinHandle<Vec<crate::jellyfin::tests::Request>>;

/// A signed-in client under a policy, as the shell leaves it.
fn library(hidden: &[u128], roots: Vec<Value>, replies: Replies) -> (Arc<Mutex<Jellyfin>>, Calls) {
    library_with(hidden, roots, replies, &Value::Null)
}

/// The same with the directories of the player's own history.
fn library_with(
    hidden: &[u128],
    roots: Vec<Value>,
    replies: Replies,
    viewing: &Value,
) -> (Arc<Mutex<Jellyfin>>, Calls) {
    let login = json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
        "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"});
    let count = roots.len();
    let mut all = vec![
        (200, login.to_string().into_bytes(), ""),
        page(roots, count),
    ];
    all.extend(replies);
    let (address, calls) = serve_with_hook(all, |_| {});
    let mut client = Jellyfin::default();
    window(
        &mut client,
        json!({"action":"login","server":address,"username":"a","password":"b"}),
    );
    let hidden: Vec<_> = hidden.iter().copied().map(hex).collect();
    let mut policy = json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":hidden});
    if !viewing.is_null() {
        policy["viewing"] = viewing.clone();
        policy["private_session"] = false.into();
    }
    window(&mut client, policy);
    (Arc::new(Mutex::new(client)), calls)
}

fn window(client: &mut Jellyfin, request: Value) -> Value {
    client.request(request.to_string().as_bytes())
}

fn titles(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect()
}

#[test]
fn without_a_sign_in_every_library_folder_is_there_and_says_what_to_do() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    let top = player.get("/v1/browse", &token).json();
    let items = top["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    for signed_out in [None, Some(Arc::default())] {
        *player.shell.jellyfin.lock().unwrap() = signed_out;
        for item in items {
            let node = item["id"].as_str().unwrap();
            let answer = player.get(&format!("/v1/browse?node={node}"), &token);
            assert_eq!((answer.status, answer.code()), (503, "unavailable".into()));
            let message = answer.json()["error"]["message"].to_string();
            assert!(message.contains("Sign in to"), "{message}");
        }
    }
    let unknown = player.get("/v1/browse?node=jellyfin.other", &token);
    assert_eq!(unknown.code(), "not_found");
}

/// #1673: the player stays signed in while its server does not answer a new content policy.
#[test]
fn a_player_whose_policy_did_not_get_through_does_not_ask_for_a_sign_in() {
    let roots = || vec![root(1, "Films", "movies")];
    let (client, calls) = library(
        &[],
        roots(),
        vec![
            (503, Vec::new(), ""),
            page(roots(), 1),
            page(vec![row(1, 11, "Tide", "Movie")], 1),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let policy =
        json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]});
    let failed = window(&mut client.lock().unwrap(), policy.clone());
    assert!(failed["error"].is_string() && failed["expired"] == false);
    let answer = player.get("/v1/browse?node=jellyfin.movies", &token);
    assert_eq!((answer.status, answer.code()), (503, "unavailable".into()));
    let message = answer.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(message, failed["error"].as_str().unwrap());
    window(&mut client.lock().unwrap(), policy);
    let listed = player.get("/v1/browse?node=jellyfin.movies", &token);
    assert_eq!(titles(&listed.json()), ["Tide"]);
    calls.join().unwrap();
}

#[test]
fn shows_lead_through_seasons_to_an_episode_that_plays_once() {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(9, 16))
        .unwrap();
    let mut series = row(2, 20, "Space", "Series");
    series["ImageTags"] = json!({"Primary":"tag"});
    let mut episode = row(21, 22, "Arrival", "Episode");
    episode["SeriesName"] = "Space".into();
    episode["ParentIndexNumber"] = 1.into();
    episode["IndexNumber"] = 3.into();
    episode["UserData"] = json!({
        "PlaybackPositionTicks":15_000_000_000_u64, "MediaSourceId":"original"
    });
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            page(vec![series], 1),
            (200, jpeg.clone(), ""),
            page(vec![row(20, 21, "Season 1", "Season")], 1),
            page(vec![episode], 1),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(Arc::clone(&client));
    let token = player.pair(CLIENT);
    let open = |id: &Value| {
        let answer = player.get(&format!("/v1/browse?node={}", id.as_str().unwrap()), &token);
        assert_eq!(answer.status, 200);
        answer.json()
    };

    let shows = open(&json!("jellyfin.shows"));
    assert_eq!(
        (titles(&shows), &shows["layout"]),
        (vec!["Space"], &json!("posters"))
    );
    let cover = shows["items"][0]["artwork"].as_str().unwrap();
    assert_eq!(player.get(cover, &token).body, jpeg);
    let seasons = open(&shows["items"][0]["id"]);
    assert_eq!(
        (titles(&seasons), &seasons["title"]),
        (vec!["Season 1"], &json!("Space"))
    );
    let episodes = open(&seasons["items"][0]["id"]);
    let item = &episodes["items"][0];
    assert_eq!(episodes["layout"], "videos");
    assert_eq!(item["subtitle"], "S1 E3");
    assert_eq!(
        (&item["duration"], &item["progress"]),
        (&json!(6000.0), &json!(0.25))
    );

    // The window never listed this episode, so it could not play it before.
    let play = json!({"id":"tap","item":item["id"],"start":"resume"});
    let answer = player.post("/v1/play", &token, &play);
    assert_eq!(answer.status, 202);
    assert_eq!(answer.json()["status"], "opening");
    assert_eq!(answer.json()["item"]["title"], "Arrival");
    assert_eq!(player.post("/v1/play", &token, &play).status, 202);
    let plays = player.shell.plays.lock().unwrap().clone();
    assert_eq!(plays.len(), 1);
    assert!(plays[0].resume);
    let PlayMedia::Jellyfin { item, position, .. } = &plays[0].media else {
        panic!("a library item");
    };
    let media = serde_json::to_value(&plays[0].media).unwrap();
    assert_eq!(media["edition"], "original");
    assert_eq!(media["position"], 1500.0);
    let mut legacy = media;
    legacy.as_object_mut().unwrap().remove("edition");
    let media: PlayMedia = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(media).unwrap(), legacy);
    assert_eq!((item.as_str(), *position), (hex(22).as_str(), 1500.0));
    // A shell that keeps typed titles reads the row it was told to play.
    let chosen = |id: &str| window(&mut client.lock().unwrap(), json!({"action":"row","id":id}));
    let row = chosen(item);
    assert_eq!(
        (&row["items"][0]["title"], &row["items"][0]["series"]),
        (&json!("Arrival"), &json!("Space"))
    );
    assert!(!chosen(&hex(77))["error"].is_null());
    let details = window(
        &mut client.lock().unwrap(),
        json!({"action":"unqueue","id":item}),
    );
    assert!(details["error"].is_null());

    // The shell reports that opening failed: nothing plays, so it is the state.
    player.shell.state.lock().unwrap().failed_play = Some(FailedPlay {
        id: plays[0].id.clone(),
        message: "The file is gone.".into(),
    });
    let failed = player.get("/v1/state", &token).json();
    assert_eq!(
        (&failed["status"], &failed["message"]),
        (&json!("error"), &json!("The file is gone."))
    );

    let unknown = json!({"id":"other","item":format!("jellyfin.video.{}", hex(77))});
    assert_eq!(
        player.post("/v1/play", &token, &unknown).code(),
        "not_found"
    );
    let lines: Vec<_> = calls
        .join()
        .unwrap()
        .into_iter()
        .map(|call| call.line)
        .collect();
    assert!(lines[2].contains(&format!("parentId={}", hex(2))));
    assert!(lines[5].contains(&format!("parentId={}", hex(21))));
}

#[test]
fn search_finds_a_show_by_its_name_and_opens_it() {
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            page(vec![row(2, 20, "Space", "Series")], 1),
            page(vec![row(1, 11, "Space film", "Movie")], 1),
            page(vec![row(20, 21, "Season 1", "Season")], 1),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(client);
    let token = player.pair(CLIENT);
    let found = player
        .get("/v1/search?source=jellyfin&q=space", &token)
        .json();
    assert_eq!(titles(&found), ["Space", "Space film"]);
    let show = &found["items"][0];
    assert_eq!(
        (&show["type"], &show["subtitle"], &found["items"][1]["type"]),
        (&json!("folder"), &json!("TV show"), &json!("video"))
    );
    let node = format!("/v1/browse?node={}", show["id"].as_str().unwrap());
    let seasons = player.get(&node, &token).json();
    assert_eq!(
        (titles(&seasons), &seasons["title"]),
        (vec!["Season 1"], &json!("Space"))
    );
    let calls = calls.join().unwrap();
    for part in [
        format!("parentId={}", hex(2)),
        "includeItemTypes=Series".into(),
        "searchTerm=space".into(),
    ] {
        assert!(calls[2].line.contains(&part), "{}", calls[2].line);
    }
}

#[test]
fn search_never_names_a_show_the_policy_cannot_place() {
    let ancestors = |root: u128, name: &str| {
        let chain = json!([{"Id":hex(root),"Name":name,"Type":"CollectionFolder"}]);
        (200, chain.to_string().into_bytes(), "")
    };
    let (client, calls) = library(
        &[9],
        vec![root(2, "Series", "tvshows"), root(9, "Hidden", "tvshows")],
        vec![
            page(
                vec![
                    row(2, 20, "Space", "Series"),
                    row(90, 30, "Space secret", "Series"),
                ],
                2,
            ),
            ancestors(2, "Series"),
            ancestors(9, "Hidden"),
            page(vec![], 0),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(client);
    let token = player.pair(CLIENT);
    let found = player
        .get("/v1/search?source=jellyfin&q=space", &token)
        .json();
    assert_eq!(titles(&found), ["Space"]);
    // Neither library's id opens the hidden show.
    for library in [2, 9] {
        let node = format!(
            "/v1/browse?node=jellyfin.folder.{}.{}",
            hex(library),
            hex(30)
        );
        assert_eq!(player.get(&node, &token).status, 404);
    }
    // The hidden library itself was never searched.
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn a_phone_neither_ends_the_windows_paging_nor_takes_its_rows() {
    let films = |from: u128, count: u128| -> Vec<Value> {
        (from..from + count)
            .map(|n| row(1, n, &format!("Film {n}"), "Movie"))
            .collect()
    };
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![
            page(films(100, 36), 72),
            // The phone opens the same library, and repeats a page.
            page(films(100, 36), 72),
            page(films(136, 36), 72),
            page(films(136, 36), 72),
            // The window goes on where it was.
            page(films(136, 36), 72),
            (200, br#"{"MediaSources":[]}"#.to_vec(), ""),
        ],
    );
    let children =
        |offset: u32| json!({"action":"children","root":hex(1),"parent":hex(1),"offset":offset});
    assert_eq!(
        window(&mut client.lock().unwrap(), children(0))["nextOffset"],
        36
    );

    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(Arc::clone(&client));
    let token = player.pair(CLIENT);
    // Issue the folder the way a list does, then page through it.
    let node = format!("/v1/browse?node=jellyfin.folder.{}.{}", hex(1), hex(1));
    assert_eq!(player.get(&node, &token).json()["next"], "36");
    for _ in 0..2 {
        let second = player.get(&format!("{node}&cursor=36"), &token).json();
        assert_eq!(titles(&second)[0], "Film 136");
        assert_eq!(second["next"], Value::Null);
    }

    let mut client = client.lock().unwrap();
    assert!(window(&mut client, children(36))["entries"].is_array());
    let played = window(&mut client, json!({"action":"play","id":hex(100)}));
    // The row is known: the refusal is about the file, not about the request.
    assert!(played["error"].as_str().unwrap().contains("Direct Play"));
    drop(client);
    assert_eq!(calls.join().unwrap().len(), 8);
}

const DENIED: &str = "This Jellyfin account cannot access that resource.";

fn denied() -> (u16, Vec<u8>, &'static str) {
    (401, crate::jellyfin::tests::NOT_PERMITTED.to_vec(), "")
}

/// The server gives this title to the account, or does not.
fn item(row: Value) -> (u16, Vec<u8>, &'static str) {
    (200, row.to_string().into_bytes(), "")
}

fn not_there() -> (u16, Vec<u8>, &'static str) {
    (404, Vec::new(), "")
}

/// What is above a film that a search found: nothing but its library.
fn above() -> (u16, Vec<u8>, &'static str) {
    let above = json!([root(1, "Films", "movies")]);
    (200, above.to_string().into_bytes(), "")
}

fn folder_node(root: u128, folder: u128) -> String {
    format!(
        "/v1/browse?node=jellyfin.folder.{}.{}",
        hex(root),
        hex(folder)
    )
}

/// What the window asks for one page of a folder.
fn opens(client: &Mutex<Jellyfin>, root: u128, folder: u128) -> Value {
    let page = json!({"action":"children","root":hex(root),"parent":hex(folder)});
    window(&mut client.lock().unwrap(), page)
}

impl Player {
    /// A player with this library, and the token of its phone.
    fn with_library(client: &Arc<Mutex<Jellyfin>>) -> (Self, String) {
        let player = Self::start();
        *player.shell.jellyfin.lock().unwrap() = Some(Arc::clone(client));
        let token = player.pair(CLIENT);
        (player, token)
    }

    /// The phone taps this title.
    fn taps(&self, token: &str, item: u128) -> u16 {
        let play = json!({"id":Uuid::new_v4(),"item":format!("jellyfin.video.{}", hex(item))});
        self.post("/v1/play", token, &play).status
    }
}

/// #1645
#[test]
fn a_refused_library_does_not_stop_a_search_of_the_others() {
    let (client, calls) = library(
        &[],
        vec![
            root(1, "Films", "movies"),
            root(2, "Series", "tvshows"),
            root(3, "More series", "tvshows"),
        ],
        vec![
            denied(),
            page(vec![row(3, 30, "Space", "Series")], 1),
            page(vec![row(1, 11, "Space film", "Movie")], 1),
            above(),
            // Once more, and nothing is found.
            denied(),
            page(vec![], 0),
            page(vec![], 0),
            // Nothing is refused, and nothing is found.
            page(vec![], 0),
            page(vec![], 0),
            page(vec![], 0),
            // The server fails on the films.
            page(vec![], 0),
            page(vec![row(3, 30, "Space", "Series")], 1),
            (500, Vec::new(), ""),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let search = || player.get("/v1/search?source=jellyfin&q=space", &token);
    assert_eq!(titles(&search().json()), ["Space", "Space film"]);
    let nothing = search();
    assert_eq!(
        (nothing.status, nothing.code()),
        (503, "unavailable".into())
    );
    assert_eq!(nothing.json()["error"]["message"], DENIED);
    let empty = search();
    assert_eq!((empty.status, titles(&empty.json()).len()), (200, 0));
    assert_eq!(titles(&search().json()), ["Space"]);
    calls.join().unwrap();
}

/// What is to be continued in a closed library a server tells all the same.
#[test]
fn a_library_that_refused_a_search_is_asked_whether_it_is_open_before_the_row_to_continue() {
    let film = || page(vec![row(1, 11, "Film", "Movie")], 1);
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            denied(), // the shows
            film(),
            film(),
            denied(), // the shows are asked first
            // They are open again.
            film(),
            page(vec![], 0),
            page(vec![row(2, 22, "Arrival", "Episode")], 1),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let list = || player.get("/v1/browse?node=jellyfin.continue", &token);
    let search = player.get("/v1/search?source=jellyfin&q=film", &token);
    assert_eq!(titles(&search.json()), ["Film"]);
    assert_eq!(titles(&list().json()), ["Film"]);
    assert_eq!(titles(&list().json()), ["Film", "Arrival"]);
    calls.join().unwrap();
}

#[test]
fn a_refused_library_leaves_the_others_in_the_row_to_continue() {
    let film = || page(vec![row(1, 11, "Film", "Movie")], 1);
    let arrival = || page(vec![row(2, 22, "Arrival", "Episode")], 1);
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            film(),
            arrival(),
            denied(), // the list of the films
            // What is to be continued in a closed library a server tells all the same. So that one is
            // asked first whether it is open again.
            denied(),
            arrival(),
            denied(), // the shows
            denied(),
            denied(),
            // Both are open again.
            page(vec![], 0),
            film(),
            page(vec![], 0),
            arrival(),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let list = || player.get("/v1/browse?node=jellyfin.continue", &token);
    assert_eq!(titles(&list().json()), ["Film", "Arrival"]);
    let films = player.get("/v1/browse?node=jellyfin.movies", &token);
    assert_eq!(films.json()["error"]["message"], DENIED);
    assert_eq!(titles(&list().json()), ["Arrival"]);
    // The phone still shows the film of the first answer.
    assert_eq!(player.taps(&token, 11), 404);
    assert_eq!(player.taps(&token, 22), 202);
    assert_eq!(player.get(&folder_node(2, 2), &token).status, 503);
    let nothing = list();
    assert_eq!(nothing.status, 503);
    assert_eq!(nothing.json()["error"]["message"], DENIED);
    assert_eq!(player.taps(&token, 22), 404);
    assert_eq!(titles(&list().json()), ["Film", "Arrival"]);
    let calls = calls.join().unwrap();
    let resumes = calls[2..]
        .iter()
        .map(|call| call.line.contains("/UserItems/Resume"));
    let resumes: Vec<_> = resumes.collect();
    let expected = [
        true, true, false, false, true, false, false, false, false, true, false, true,
    ];
    assert_eq!(resumes, expected);
}

/// The phone meets the refusal, and the window still shows what it has closed.
#[test]
fn what_is_refused_to_a_phone_is_closed_for_the_window() {
    let series = || page(vec![row(2, 20, "Space", "Series")], 1);
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            page(vec![row(1, 11, "Film", "Movie")], 1),
            series(),
            page(vec![row(20, 22, "Arrival", "Episode")], 1),
            page(vec![row(20, 22, "Arrival", "Episode")], 1),
            denied(),
            item(row(1, 11, "Film", "Movie")), // the phone has no list with it
            series(),
            page(vec![row(20, 22, "Arrival", "Episode")], 1),
        ],
    );
    for (root, folder) in [(1, 1), (2, 2), (2, 20)] {
        assert!(opens(&client, root, folder)["error"].is_null());
    }
    let queue = |n: u128| {
        let entry = json!({"action":"enqueue","id":hex(n),"version":"first","selection":{"revision":"pin"}});
        window(&mut client.lock().unwrap(), entry)
    };
    queue(11);
    queue(22);
    let (player, token) = Player::with_library(&client);
    let season = folder_node(2, 20);
    assert_eq!(titles(&player.get(&season, &token).json()), ["Arrival"]);
    let shows = player.get("/v1/browse?node=jellyfin.shows", &token);
    assert_eq!(shows.status, 503);
    assert_eq!(shows.json()["error"]["message"], DENIED);

    assert_eq!(player.get(&season, &token).status, 404);
    assert_eq!(player.taps(&token, 22), 404);
    assert_eq!(player.taps(&token, 11), 202, "that is another library");
    let row = |n: u128| {
        let row = json!({"action":"row","id":hex(n)});
        window(&mut client.lock().unwrap(), row)
    };
    assert!(row(22)["error"].is_string());
    assert!(row(11)["error"].is_null());
    // The window hears of it at its next click there. The server is not asked for that.
    let told = opens(&client, 2, 20);
    assert_eq!(told["accessDenied"], true);
    let closed = told["closed"].as_array().unwrap();
    for folder in [2, 20] {
        let folder = json!({"root":hex(2),"id":hex(folder)});
        assert!(closed.contains(&folder), "{told}");
    }
    let queued = told["queued"].as_array().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["id"], hex(11));
    // The library is listed again, and so is what is in it.
    assert!(opens(&client, 2, 2)["error"].is_null());
    assert!(opens(&client, 2, 20)["error"].is_null());
    calls.join().unwrap();
}

/// What a phone closed is told with the next refusal in the window, unless it is open again.
#[test]
fn the_window_hears_once_and_only_of_what_is_still_closed() {
    let show = |library: u128| page(vec![row(library, library * 10, "Show", "Series")], 1);
    let (client, calls) = library(
        &[],
        vec![
            root(2, "Series", "tvshows"),
            root(3, "More", "tvshows"),
            root(4, "Last", "tvshows"),
        ],
        vec![
            show(2),
            show(3),
            denied(),
            denied(),
            show(3),
            denied(),
            denied(),
        ],
    );
    opens(&client, 2, 2);
    opens(&client, 3, 3);
    let (player, token) = Player::with_library(&client);
    for library in [2, 3] {
        assert_eq!(
            player.get(&folder_node(library, library), &token).status,
            503
        );
    }
    assert!(opens(&client, 3, 3)["error"].is_null());
    let told = |reply: &Value| {
        let closed = reply["closed"].as_array().unwrap().iter();
        let mut ids: Vec<_> = closed
            .map(|f| f["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };
    let refused = opens(&client, 4, 4);
    assert_eq!(told(&refused), [hex(2), hex(4), hex(20)]);
    assert_eq!(told(&opens(&client, 4, 4)), [hex(4)]);
    calls.join().unwrap();
}

#[test]
fn what_is_refused_to_the_window_is_closed_for_a_phone() {
    let (client, calls) = library(
        &[],
        vec![
            root(1, "Movies", "movies"),
            root(4, "Lectures", "movies"),
            root(2, "Series", "tvshows"),
        ],
        vec![
            page(
                vec![row(1, 11, "Film", "Movie"), row(1, 12, "Other", "Movie")],
                2,
            ),
            page(vec![row(4, 41, "Lecture", "Movie")], 1),
            page(
                vec![
                    row(2, 20, "Space", "Series"),
                    row(2, 30, "Ground", "Series"),
                ],
                2,
            ),
            page(vec![row(20, 22, "Arrival", "Episode")], 1),
            denied(),
            denied(),
            page(vec![row(30, 33, "Landing", "Episode")], 1),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let lectures = format!("/v1/browse?node=jellyfin.movies.{}", hex(4));
    for list in [
        "/v1/browse?node=jellyfin.movies",
        &lectures,
        "/v1/browse?node=jellyfin.shows",
        &folder_node(2, 20),
    ] {
        assert_eq!(player.get(list, &token).status, 200);
    }
    // The window got the row of the film with the choice, and only with that.
    assert_eq!(player.taps(&token, 11), 202);
    let row = || {
        let row = json!({"action":"row","id":hex(11)});
        window(&mut client.lock().unwrap(), row)
    };
    assert!(row()["error"].is_null());
    assert_eq!(opens(&client, 1, 1)["accessDenied"], true);
    assert!(
        row()["error"].is_string(),
        "the choice does not keep it open"
    );
    assert_eq!(player.taps(&token, 11), 404);
    assert_eq!(player.taps(&token, 12), 404);
    assert_eq!(player.taps(&token, 41), 202);
    // One show, and not the library that it is in.
    assert_eq!(opens(&client, 2, 20)["accessDenied"], true);
    assert_eq!(player.taps(&token, 22), 404);
    assert_eq!(player.get(&folder_node(2, 20), &token).status, 404);
    let other = player.get(&folder_node(2, 30), &token);
    assert_eq!(titles(&other.json()), ["Landing"]);
    calls.join().unwrap();
}

#[test]
fn a_refused_folder_on_the_phone_takes_nothing_else_from_it() {
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            page(vec![row(1, 11, "Film", "Movie")], 1),
            page(
                vec![
                    row(2, 20, "Space", "Series"),
                    row(2, 30, "Ground", "Series"),
                ],
                2,
            ),
            denied(),
            page(vec![row(30, 33, "Landing", "Episode")], 1),
            denied(),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let films = "/v1/browse?node=jellyfin.movies";
    assert_eq!(player.get(films, &token).status, 200);
    assert_eq!(
        player.get("/v1/browse?node=jellyfin.shows", &token).status,
        200
    );
    assert_eq!(player.get(&folder_node(2, 20), &token).status, 503);
    assert_eq!(player.get(&folder_node(2, 20), &token).status, 404);
    assert_eq!(player.get(&folder_node(2, 30), &token).status, 200);
    assert_eq!(player.taps(&token, 11), 202);
    // The library of films is refused as its list is asked for again.
    let refused = player.get(films, &token);
    assert_eq!(refused.json()["error"]["message"], DENIED);
    assert_eq!(player.taps(&token, 11), 404);
    assert_eq!(player.taps(&token, 33), 202);
    calls.join().unwrap();
}

/// A search does not say which library a film is in. After a refusal the server is asked.
#[test]
fn a_film_from_a_search_is_asked_for_again_after_a_refusal() {
    let film = |n: u128| row(90, n, &format!("Space {n}"), "Movie");
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(4, "Lectures", "movies")],
        vec![
            page(vec![film(11), film(41)], 2),
            above(),
            denied(),
            not_there(),
            item(film(41)),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let found = player.get("/v1/search?source=jellyfin&q=space", &token);
    assert_eq!(titles(&found.json()).len(), 2);
    assert_eq!(player.taps(&token, 11), 202);
    assert_eq!(opens(&client, 1, 1)["accessDenied"], true);
    assert_eq!(player.taps(&token, 11), 404);
    assert_eq!(player.taps(&token, 11), 404, "and that is settled");
    for _ in 0..2 {
        assert_eq!(player.taps(&token, 41), 202);
    }
    calls.join().unwrap();
}

/// The phone found the film by a search and chose it. The window lists it in a library.
#[test]
fn a_film_chosen_on_the_phone_ends_for_the_window_with_its_library() {
    let film = || row(1, 11, "Film", "Movie");
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![
            page(vec![film()], 1),
            page(vec![film()], 1),
            page(vec![], 0),
            denied(),
        ],
    );
    opens(&client, 1, 1);
    let entry =
        json!({"action":"enqueue","id":hex(11),"version":"first","selection":{"revision":"pin"}});
    window(&mut client.lock().unwrap(), entry);
    let (player, token) = Player::with_library(&client);
    player.get("/v1/search?source=jellyfin&q=film", &token);
    assert_eq!(player.taps(&token, 11), 202);
    opens(&client, 1, 1); // the page of the window does not list it any more
    let refused = opens(&client, 1, 1);
    assert_eq!(refused["queued"], json!([]));
    let row = json!({"action":"row","id":hex(11)});
    assert!(window(&mut client.lock().unwrap(), row)["error"].is_string());
    assert_eq!(player.taps(&token, 11), 404);
    calls.join().unwrap();
}

/// The window has read a part of a library when the phone meets the refusal.
#[test]
fn the_next_page_in_the_window_tells_what_a_phone_has_closed() {
    // Whether the phone has opened the library again before the window goes on.
    for again in [false, true] {
        let films = || {
            let films = (100..136).map(|n| row(1, n, &format!("Film {n}"), "Movie"));
            page(films.collect(), 72)
        };
        let mut replies = vec![films(), denied()];
        replies.extend(again.then(films));
        replies.push(films());
        let (client, calls) = library(&[], vec![root(1, "Films", "movies")], replies);
        assert_eq!(opens(&client, 1, 1)["nextOffset"], 36);
        let (player, token) = Player::with_library(&client);
        for status in [503, 200].into_iter().take(1 + usize::from(again)) {
            assert_eq!(player.get(&folder_node(1, 1), &token).status, status);
        }
        let next = json!({"action":"children","root":hex(1),"parent":hex(1),"offset":36});
        let told = window(&mut client.lock().unwrap(), next);
        assert_eq!(told["accessDenied"], true, "{again}: {told}");
        assert_eq!(told["closed"], json!([{"root":hex(1),"id":hex(1)}]));
        assert_eq!(opens(&client, 1, 1)["nextOffset"], 36);
        calls.join().unwrap();
    }
}

/// A shelf of the window lists the film as well. That does not open it for the phone.
#[test]
fn a_film_of_a_refused_library_is_asked_for_when_only_the_window_lists_it() {
    let film = |n: u128| row(1, n, &format!("Film {n}"), "Movie");
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![
            page(vec![film(11), film(12)], 2),
            page(vec![film(11), film(12)], 2),
            denied(),
            not_there(),
            item(film(12)),
        ],
    );
    let recent = json!({"action":"recent","browse":true});
    let listed = window(&mut client.lock().unwrap(), recent);
    assert!(listed["error"].is_null(), "{listed}");
    let (player, token) = Player::with_library(&client);
    let films = "/v1/browse?node=jellyfin.movies";
    assert_eq!(player.get(films, &token).status, 200);
    assert_eq!(player.get(films, &token).status, 503);
    assert_eq!(player.taps(&token, 11), 404);
    for _ in 0..2 {
        assert_eq!(player.taps(&token, 12), 202, "the server has it elsewhere");
    }
    calls.join().unwrap();
}

/// Two libraries list the film, and one of them is refused.
#[test]
fn a_film_chosen_on_the_phone_stays_with_the_library_that_is_open() {
    let film = |library: u128| page(vec![row(library, 11, "Film", "Movie")], 1);
    let (client, calls) = library(
        &[],
        vec![root(1, "Movies", "movies"), root(4, "Lectures", "movies")],
        vec![film(1), film(4), denied(), denied()],
    );
    let (player, token) = Player::with_library(&client);
    let lectures = format!("/v1/browse?node=jellyfin.movies.{}", hex(4));
    for list in ["/v1/browse?node=jellyfin.movies", &lectures] {
        assert_eq!(player.get(list, &token).status, 200);
    }
    assert_eq!(player.taps(&token, 11), 202);
    let row = || {
        let row = json!({"action":"row","id":hex(11)});
        window(&mut client.lock().unwrap(), row)
    };
    opens(&client, 1, 1);
    assert!(row()["error"].is_null(), "the other library lists it");
    opens(&client, 4, 4);
    assert!(row()["error"].is_string());
    calls.join().unwrap();
}

/// The server has just said that it has the film no more, and the window still lists it.
#[test]
fn a_film_that_the_server_denied_stays_closed_though_a_shelf_of_the_window_has_it() {
    let film = || row(90, 11, "Film", "Movie");
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![
            page(vec![film()], 1),
            page(vec![film()], 1),
            above(),
            denied(),
            not_there(),
            not_there(),
        ],
    );
    let recent = json!({"action":"recent","browse":true});
    assert!(window(&mut client.lock().unwrap(), recent)["error"].is_null());
    let (player, token) = Player::with_library(&client);
    player.get("/v1/search?source=jellyfin&q=film", &token);
    opens(&client, 1, 1);
    for _ in 0..2 {
        assert_eq!(player.taps(&token, 11), 404);
    }
    calls.join().unwrap();
}

/// The list to continue is one of the whole library and names no show. The show is refused.
#[test]
fn an_episode_to_continue_is_asked_for_after_its_show_was_refused() {
    let mut poster = row(20, 22, "Arrival", "Episode");
    poster["ImageTags"] = json!({"Primary":"tag"});
    let mut show = row(2, 20, "Space", "Series");
    show["ImageTags"] = json!({"Primary":"tag"});
    let mut other = row(2, 30, "Ground", "Series");
    other["ImageTags"] = json!({"Primary":"tag"});
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(9, 16))
        .unwrap();
    let (client, calls) = library(
        &[],
        vec![root(2, "Series", "tvshows"), root(4, "More", "tvshows")],
        vec![
            page(vec![poster], 1),
            page(vec![row(41, 42, "Landing", "Episode")], 1),
            page(vec![show, other], 2),
            denied(),
            not_there(),
            (200, jpeg, ""),
        ],
    );
    let (player, token) = Player::with_library(&client);
    let artwork = |n: u128| {
        let picture = format!("/v1/artwork?id=jellyfin.{}", hex(n));
        player.get(&picture, &token).status
    };
    player.get("/v1/browse?node=jellyfin.continue", &token);
    player.get(&folder_node(2, 2), &token);
    assert_eq!(player.get(&folder_node(2, 20), &token).status, 503);
    // Its picture is a trace as well. The answer to that holds for the title too.
    assert_eq!(artwork(22), 404);
    assert_eq!(player.taps(&token, 22), 404);
    assert_eq!(player.taps(&token, 42), 202, "that is another library");
    assert_eq!(artwork(20), 404, "the show itself");
    // The server is asked for a picture, and not whether the show is there.
    assert_eq!(artwork(30), 200);
    let calls = calls.join().unwrap();
    assert!(
        calls[6].line.contains(&format!("/Items/{} ", hex(22))),
        "{}",
        calls[6].line
    );
    drop(client);
}

/// One library was deleted on the server, or the server fails on it.
#[test]
fn a_library_that_fails_does_not_stop_a_search_of_the_others() {
    let failed = |status: u16| (status, Vec::new(), "");
    let signed_in = || {
        let user = json!({"Id":hex(21),"Name":"Viewer"});
        (200, user.to_string().into_bytes(), "")
    };
    let show = || page(vec![row(3, 30, "Space", "Series")], 1);
    let (client, calls) = library(
        &[],
        vec![
            root(2, "Series", "tvshows"),
            root(3, "More series", "tvshows"),
        ],
        vec![
            page(vec![row(20, 22, "Arrival", "Episode")], 1), // in the window
            // Deleted.
            failed(400),
            show(),
            page(vec![], 0),
            // It fails, and the server is there.
            failed(500),
            signed_in(),
            show(),
            failed(500),
            // The same, and nothing is found.
            failed(400),
            page(vec![], 0),
            page(vec![], 0),
            // The row to continue.
            failed(400),
            page(vec![row(30, 33, "Landing", "Episode")], 1),
            // The server is away: the other library is not asked.
            failed(503),
            failed(503),
            // It is back.
            page(vec![], 0),
            show(),
            page(vec![], 0),
        ],
    );
    opens(&client, 2, 2);
    let entry =
        json!({"action":"enqueue","id":hex(22),"version":"first","selection":{"revision":"pin"}});
    window(&mut client.lock().unwrap(), entry);
    let is_queued = || {
        let queued = json!({"action":"unqueue","id":"another"});
        let queued = window(&mut client.lock().unwrap(), queued);
        queued["queued"][0]["id"] == hex(22)
    };
    assert!(is_queued());
    let (player, token) = Player::with_library(&client);
    let search = || player.get("/v1/search?source=jellyfin&q=space", &token);
    for _ in 0..2 {
        assert_eq!(titles(&search().json()), ["Space"]);
    }
    assert_eq!(search().status, 503);
    let row = player.get("/v1/browse?node=jellyfin.continue", &token);
    assert_eq!(titles(&row.json()), ["Landing"]);
    // It failed, and was not refused: what is in it stays open.
    assert!(is_queued());
    assert_eq!(search().status, 503);
    assert!(is_queued());
    assert_eq!(titles(&search().json()), ["Space"]);
    let calls = calls.join().unwrap();
    // The two of the server that is away are the list of one library and the account.
    let lines: Vec<_> = calls.iter().rev().take(5).map(|call| &call.line).collect();
    assert!(
        lines[3].contains("/Users/Me") && lines[4].contains(&hex(2)),
        "{lines:?}"
    );
}

/// The phone gives up after 20 s, and the window waits for the same client.
#[test]
fn what_a_phone_asks_of_the_library_has_one_time_limit() {
    let (client, calls) = library(&[], vec![root(1, "Films", "movies")], vec![]);
    let (player, _) = Player::with_library(&client);
    let left = || Ok(crate::jellyfin::turn_left());
    let catalogue = super::catalogue::RemoteCatalogue::new(YoutubeBrowseClient::default());
    let left = catalogue.jellyfin(&*player.shell, |_| left()).ok().unwrap();
    assert!(left.is_some_and(|left| left < Duration::from_secs(20)));
    calls.join().unwrap();
}

/// The shows took all the time there was. The client is busy, and it is not waited for.
#[test]
fn films_that_there_was_no_time_for_are_said_to_be_missing() {
    let (client, calls) = library(&[], vec![root(1, "Films", "movies")], vec![]);
    let (player, _) = Player::with_library(&client);
    let catalogue = super::catalogue::RemoteCatalogue::new(YoutubeBrowseClient::default());
    let busy = client.lock().unwrap();
    let films = crate::jellyfin::in_turn(Duration::ZERO, || {
        catalogue.films(&*player.shell, "space").ok().unwrap()
    });
    let why = films.expect_err("nobody has looked");
    assert!(why.starts_with("Could not reach Jellyfin"), "{why}");
    drop(busy);
    calls.join().unwrap();
}

/// Another request of the phone holds the client. The time of this one runs meanwhile.
#[test]
fn a_phone_waits_for_the_client_within_the_same_limit() {
    let (client, calls) = library(&[], vec![root(1, "Films", "movies")], vec![]);
    let (player, _) = Player::with_library(&client);
    let shell = Arc::clone(&player.shell);
    let youtube = YoutubeBrowseClient::default();
    let catalogue = Arc::new(super::catalogue::RemoteCatalogue::new(youtube));
    let held = client.lock().unwrap();
    let asks = Arc::clone(&catalogue);
    let waits = std::thread::spawn(move || {
        // In this order: whatever holds the thread up in between only makes it less.
        let ends = |_: &mut Jellyfin| {
            let now = std::time::Instant::now();
            Ok(crate::jellyfin::turn_left().map(|left| now + left))
        };
        asks.jellyfin(&*shell, ends).ok().flatten().unwrap()
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !catalogue.is_in_turn() {
        assert!(std::time::Instant::now() < deadline, "it never began");
        std::thread::sleep(Duration::from_millis(2));
    }
    // Its time runs by now, and not only from when it gets the client.
    let begun = std::time::Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    drop(held);
    let ends = waits.join().unwrap();
    let limit = Duration::from_secs(16);
    assert!(ends <= begun + limit, "{:?} later", ends - begun - limit);
    calls.join().unwrap();
}

/// Outside its hours the account gets the same answer for everything. That closes nothing.
#[test]
fn an_account_outside_its_hours_loses_nothing_by_a_search_of_the_phone() {
    let closed = || (403, crate::jellyfin::tests::OUT_OF_HOURS.to_vec(), "");
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies"), root(2, "Series", "tvshows")],
        vec![
            page(vec![row(1, 11, "Film", "Movie")], 1),
            closed(),
            closed(),
            closed(),
            page(vec![row(1, 11, "Film", "Movie")], 1),
        ],
    );
    opens(&client, 1, 1);
    let entry =
        json!({"action":"enqueue","id":hex(11),"version":"first","selection":{"revision":"pin"}});
    window(&mut client.lock().unwrap(), entry);
    let (player, token) = Player::with_library(&client);
    for list in [
        "/v1/search?source=jellyfin&q=film",
        "/v1/browse?node=jellyfin.continue",
        "/v1/browse?node=jellyfin.movies",
    ] {
        let answer = player.get(list, &token);
        assert_eq!(answer.status, 503, "{list}");
        let message = answer.json()["error"]["message"].to_string();
        assert!(
            message.contains("hours may be limited"),
            "{list}: {message}"
        );
    }
    let row = json!({"action":"row","id":hex(11)});
    assert!(window(&mut client.lock().unwrap(), row)["error"].is_null());
    assert_eq!(player.taps(&token, 11), 202);
    assert!(opens(&client, 1, 1)["error"].is_null());
    let queued = json!({"action":"unqueue","id":"another"});
    let queued = window(&mut client.lock().unwrap(), queued);
    assert_eq!(queued["queued"][0]["id"], hex(11));
    calls.join().unwrap();
}

/// Nobody knows where the queued film is from, and a phone has chosen many others since.
#[test]
fn a_refusal_leaves_a_queued_film_that_is_not_from_there() {
    let films = || {
        page(
            (100..118).map(|n| row(90, n, "Film", "Movie")).collect(),
            18,
        )
    };
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![page(vec![], 0), films(), above(), denied()],
    );
    opens(&client, 1, 1);
    let (player, token) = Player::with_library(&client);
    player.get("/v1/search?source=jellyfin&q=film", &token);
    assert_eq!(player.taps(&token, 100), 202);
    let entry =
        json!({"action":"enqueue","id":hex(100),"version":"first","selection":{"revision":"pin"}});
    window(&mut client.lock().unwrap(), entry);
    for n in 101..118 {
        assert_eq!(player.taps(&token, n), 202);
    }
    let refused = opens(&client, 1, 1);
    assert_eq!(refused["queued"][0]["id"], hex(100), "{refused}");
    calls.join().unwrap();
}

#[test]
fn a_phone_reads_the_players_own_sentence_about_a_disc_image() {
    let disc = json!({"MediaSources":[{"Id":hex(11),"Protocol":"File","Container":"ts",
        "SupportsDirectPlay":true,"VideoType":"Iso","IsoType":"BluRay"}]});
    let (client, calls) = library(
        &[],
        vec![root(1, "Films", "movies")],
        vec![
            page(vec![row(1, 11, "Disc", "Movie")], 1),
            (200, disc.to_string().into_bytes(), ""),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(Arc::clone(&client));
    let token = player.pair(CLIENT);
    let films = player.get("/v1/browse?node=jellyfin.movies", &token).json();
    let play = json!({"id":"tap","item":films["items"][0]["id"]});
    assert_eq!(player.post("/v1/play", &token, &play).status, 202);

    // What a shell does: ask the core, and report its refusal for this play.
    let refused = window(
        &mut client.lock().unwrap(),
        json!({"action":"play","id":hex(11)}),
    );
    let chosen = player.shell.plays.lock().unwrap()[0].id.clone();
    player.shell.state.lock().unwrap().failed_play = Some(FailedPlay {
        id: chosen,
        message: refused["error"].as_str().unwrap().into(),
    });
    let state = player.get("/v1/state", &token).json();
    assert_eq!(
        (&state["status"], &state["message"]),
        (
            &json!("error"),
            &json!("OK Player cannot play disc images from Jellyfin yet.")
        )
    );
    calls.join().unwrap();
}

#[test]
fn the_players_visibility_policy_hides_the_same_titles_from_a_phone() {
    let ancestors = |root: u128, name: &str| {
        let chain = json!([{"Id":hex(root),"Name":name,"Type":"CollectionFolder"}]);
        (200, chain.to_string().into_bytes(), "")
    };
    let (client, calls) = library(
        &[9],
        vec![root(1, "Films", "movies"), root(9, "Hidden", "tvshows")],
        vec![
            page(
                vec![row(1, 11, "Open", "Movie"), row(90, 12, "Secret", "Movie")],
                2,
            ),
            ancestors(1, "Films"),
            ancestors(9, "Hidden"),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(client);
    let token = player.pair(CLIENT);
    assert_eq!(
        titles(&player.get("/v1/browse?node=jellyfin.movies", &token).json()),
        ["Open"]
    );
    let shows = player.get("/v1/browse?node=jellyfin.shows", &token).json();
    assert!(titles(&shows).is_empty());
    let secret = json!({"id":"x","item":format!("jellyfin.video.{}", hex(12))});
    assert_eq!(player.post("/v1/play", &token, &secret).status, 404);
    let forged = format!("/v1/browse?node=jellyfin.folder.{}.{}", hex(9), hex(9));
    assert_eq!(player.get(&forged, &token).status, 404);
    calls.join().unwrap();
}

#[test]
fn what_the_user_took_off_home_is_not_offered_to_the_phone() {
    let directory = tempfile::tempdir().unwrap();
    let mut film = row(1, 11, "Watched", "Movie");
    film["UserData"] = json!({"PlaybackPositionTicks":6_000_000_000_u64,
        "LastPlayedDate":"2026-12-01T00:00:00Z"});
    let (client, calls) = library_with(
        &[],
        vec![root(1, "Films", "movies")],
        vec![page(vec![film.clone()], 1), page(vec![film], 1)],
        &json!({"directory":directory.path(),"data_directory":directory.path()}),
    );
    let listed = client.lock().unwrap().remote_continue().unwrap().rows;
    let mut history = crate::history::History::default();
    assert!(history.remote_dismissals.set_hidden(
        listed[0]["remoteID"].as_str().unwrap(),
        listed[0]["lastPlayed"].as_i64().unwrap(),
        false,
        true,
    ));
    std::fs::write(
        directory.path().join("history.json"),
        serde_json::to_vec(&history).unwrap(),
    )
    .unwrap();
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(client);
    let token = player.pair(CLIENT);
    let page = player.get("/v1/browse?node=jellyfin.continue", &token);
    assert_eq!((page.status, titles(&page.json()).len()), (200, 0));
    calls.join().unwrap();
}

#[test]
fn film_libraries_stay_apart_and_the_main_one_leads() {
    let watched = |parent: u128, n: u128, name: &str, kind: &str, date: &str| {
        let mut row = row(parent, n, name, kind);
        row["UserData"] = json!({"PlaybackPositionTicks":6_000_000_000_u64,"LastPlayedDate":date});
        row
    };
    let mut poster = watched(2, 11, "Main film", "Movie", "2026-01-02T00:00:00Z");
    poster["ImageTags"] = json!({"Primary":"tag"});
    poster["ProductionYear"] = 2013.into();
    let (client, calls) = library(
        &[],
        vec![
            root(1, "Lectures", "movies"),
            root(2, "Movies", "movies"),
            root(3, "Series", "tvshows"),
        ],
        vec![
            page(vec![poster.clone()], 1),
            page(vec![row(1, 12, "Lecture", "Movie")], 1),
            page(vec![poster], 1),
            page(
                vec![watched(3, 13, "Newest", "Episode", "2026-01-03T00:00:00Z")],
                1,
            ),
        ],
    );
    let player = Player::start();
    *player.shell.jellyfin.lock().unwrap() = Some(client);
    let token = player.pair(CLIENT);
    let open = |id: &str| player.get(&format!("/v1/browse?node={id}"), &token);

    let top = player.get("/v1/browse", &token).json();
    let films: Vec<_> = top["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["role"] == "movies")
        .map(|item| {
            (
                item["title"].as_str().unwrap(),
                item["id"].as_str().unwrap(),
            )
        })
        .collect();
    let lectures = format!("jellyfin.movies.{}", hex(1));
    assert_eq!(
        films,
        [
            ("Movies", "jellyfin.movies"),
            ("Lectures", lectures.as_str())
        ]
    );
    assert_eq!(titles(&open("jellyfin.movies").json()), ["Main film"]);
    let other = open(&lectures).json();
    assert_eq!(
        (titles(&other), &other["title"]),
        (vec!["Lecture"], &json!("Lectures"))
    );
    // A library of another kind is not opened by a made-up id.
    let forged = open(&format!("jellyfin.movies.{}", hex(3)));
    assert_eq!(forged.code(), "not_found");
    assert_eq!(
        titles(&open("jellyfin.continue").json()),
        ["Newest", "Main film"]
    );

    // The shell names the item behind a location that says nothing.
    *player.shell.state.lock().unwrap() = HostState {
        status: PlaybackStatus::Playing,
        title: Some("Main film".into()),
        media: Some("okpjellyfin://opaque".into()),
        item: Some(hex(11)),
        ..HostState::default()
    };
    let playing = player.get("/v1/state", &token).json()["item"].clone();
    assert_eq!(playing["subtitle"], "2013");
    assert_eq!(
        playing["artwork"],
        format!("/v1/artwork?id=jellyfin.{}", hex(11))
    );

    let lines: Vec<_> = calls
        .join()
        .unwrap()
        .into_iter()
        .map(|call| call.line)
        .collect();
    for (line, library) in lines[2..].iter().zip([2, 1, 2, 3]) {
        assert!(
            line.contains(&format!("parentId={}", hex(library))),
            "{line}"
        );
    }
    assert!(lines[4].contains("/UserItems/Resume"));
}

// ---- YouTube ---------------------------------------------------------------

#[test]
fn subscriptions_use_the_sign_in_and_search_never_does() {
    let settings = json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": "100000000000000000001"});
    let site = youtube::Server::start(vec![
        youtube::http(
            200,
            &[],
            &crate::youtube_channel::tests::web_page(&settings),
        ),
        youtube::http(200, &[], &youtube::legacy_subscriptions_reply().to_string()),
        youtube::http(200, &[], &youtube::search_reply().to_string()),
        youtube::http(200, &[], &youtube::search_reply().to_string()),
    ]);
    let player = Player::with(YoutubeBrowseClient::for_loopback_test(
        site.origin.clone(),
        youtube::NOW,
    ));
    let token = player.pair(CLIENT);
    *player.shell.youtube.lock().unwrap() = YoutubeAccount::Cookies(youtube::signed_jar());
    let feed = player
        .get("/v1/browse?node=youtube.subscriptions", &token)
        .json();
    assert_eq!(feed["layout"], "videos");
    assert_eq!(feed["next"], "4qmFsgLegacyNext");
    assert_eq!(feed["title"], "Subscriptions");
    assert!(!titles(&feed).contains(&"Album premiere"));
    // A cursor the player never gave out does not reach the account.
    let made_up = "/v1/browse?node=youtube.subscriptions&cursor=4qmFsgMadeUp";
    assert_eq!(player.get(made_up, &token).code(), "not_found");
    let item = &feed["items"][0];
    assert_eq!(item["title"], "Kernel scheduling deep dive");
    assert_eq!(item["subtitle"], "Dev Channel · 3 days ago");
    assert_eq!(
        (&item["duration"], &item["progress"]),
        (&json!(2467.0), &json!(1.0))
    );

    let found = player
        .get("/v1/search?source=youtube&q=home%20lab", &token)
        .json();
    let cursor = found["next"].as_str().unwrap();
    let next = format!("/v1/search?source=youtube&q=home%20lab&cursor={cursor}");
    assert_eq!(player.get(&next, &token).status, 200);

    let play = json!({"id":"y","item":item["id"],"start":"beginning"});
    assert_eq!(player.post("/v1/play", &token, &play).status, 202);
    let request = player.shell.plays.lock().unwrap()[0].clone();
    assert!(!request.resume);
    assert_eq!(
        request.media,
        PlayMedia::Youtube {
            url: "https://www.youtube.com/watch?v=vidLegacy01".into()
        }
    );
    // Once the page plays, whoever opened it, the state names it.
    *player.shell.state.lock().unwrap() = HostState {
        status: PlaybackStatus::Playing,
        media: Some("https://youtu.be/vidLegacy01".into()),
        source: 5,
        ..HostState::default()
    };
    let state = player.get("/v1/state", &token).json();
    assert_eq!(state["item"]["title"], "Kernel scheduling deep dive");
    // While it opens, the player only has the end of the link for a title.
    let shown = |media: &str, title: &str| {
        *player.shell.state.lock().unwrap() = HostState {
            status: PlaybackStatus::Opening,
            title: Some(title.into()),
            media: Some(media.into()),
            source: 6,
            ..HostState::default()
        };
        player.get("/v1/state", &token).json()["item"]["title"].clone()
    };
    let listed = "https://www.youtube.com/watch?v=vidLegacy01";
    let unlisted = "https://www.youtube.com/watch?v=vidUnseen01";
    assert_eq!(
        shown(listed, "watch?v=vidLegacy01"),
        "Kernel scheduling deep dive"
    );
    assert_eq!(shown(unlisted, "watch?v=vidUnseen01"), "YouTube video");
    assert_eq!(shown(unlisted, "A real name"), "A real name");
    // Only a YouTube page is held to that: a file keeps any name it has.
    assert_eq!(
        shown("/films/watch?v=1.mkv", "watch?v=1.mkv"),
        "watch?v=1.mkv"
    );

    let requests = site.finish();
    assert_eq!(requests[0].target, "/");
    assert!(requests[1].headers.contains("sapisidhash"));
    let page_id = "x-goog-pageid: 100000000000000000001\r\n";
    assert!(requests[1].headers.contains(page_id));
    assert_eq!(requests.len(), 4);
    for search in &requests[2..] {
        assert!(!search.headers.contains("x-goog-pageid"));
        assert!(search.target.contains("/search"));
        assert!(!search.headers.contains("cookie:"));
        assert!(!search.headers.contains("authorization:"));
    }
    assert_eq!(requests[2].body["query"], "home lab");
}

#[test]
fn cookies_renewed_with_the_channel_are_kept_when_the_list_is_not_read() {
    let site = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let origin = format!("http://{}", site.local_addr().unwrap());
    let client = YoutubeBrowseClient::for_loopback_test(origin, youtube::NOW);
    let player = Player::with(client);
    let token = player.pair(CLIENT);
    *player.shell.youtube.lock().unwrap() = YoutubeAccount::Cookies(youtube::signed_jar());
    let shell = player.shell.clone();
    let served = std::thread::spawn(move || {
        let settings = json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": "100000000000000000001"});
        let renewed = "Set-Cookie: SIDCC=renewed; Domain=.youtube.com; Path=/; Secure";
        let web_page = crate::youtube_channel::tests::web_page(&settings);
        let list = youtube::legacy_subscriptions_reply().to_string();
        let mut last = String::new();
        for reply in [
            youtube::http(200, &[renewed], &web_page),
            youtube::http(200, &[], &list),
        ] {
            let (mut stream, _) = site.accept().unwrap();
            let mut text = Vec::new();
            let mut chunk = [0; 4096];
            while !text.windows(4).any(|end| end == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                text.extend_from_slice(&chunk[..n]);
            }
            last = String::from_utf8_lossy(&text).to_lowercase();
            if last.starts_with("get / ") {
                // The session becomes private before the list is asked for.
                *shell.youtube.lock().unwrap() = YoutubeAccount::Private;
            }
            stream.write_all(reply.as_bytes()).unwrap();
            let _ = stream.shutdown(Shutdown::Write);
            let _ = stream.read_to_end(&mut Vec::new());
        }
        last
    });
    let subscriptions = "/v1/browse?node=youtube.subscriptions";
    assert_ne!(player.get(subscriptions, &token).status, 200);
    *player.shell.youtube.lock().unwrap() = YoutubeAccount::Cookies(youtube::signed_jar());
    assert_eq!(player.get(subscriptions, &token).status, 200);
    let list = served.join().unwrap();
    assert!(list.starts_with("post /youtubei/v1/browse"));
    assert!(list.contains("sidcc=renewed"));
}

#[test]
fn a_phone_sees_the_channel_of_the_sign_in_there_is_now() {
    let web_page = |id: &str| {
        let settings = json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": id});
        youtube::http(
            200,
            &[],
            &crate::youtube_channel::tests::web_page(&settings),
        )
    };
    let feed = || youtube::http(200, &[], &youtube::legacy_subscriptions_reply().to_string());
    let site = youtube::Server::start(vec![
        youtube::http(500, &[], ""),
        feed(),
        web_page("100000000000000000001"),
        feed(),
        feed(),
        web_page("100000000000000000002"),
        feed(),
        web_page("100000000000000000002"),
        feed(),
    ]);
    let client = YoutubeBrowseClient::for_loopback_test(site.origin.clone(), youtube::NOW);
    let player = Player::with(client);
    let token = player.pair(CLIENT);
    let set = |account| *player.shell.youtube.lock().unwrap() = account;
    let title = || {
        let reply = player.get("/v1/browse?node=youtube.subscriptions", &token);
        reply.json()["title"].as_str().unwrap().to_owned()
    };
    set(YoutubeAccount::Cookies(youtube::signed_jar()));
    assert_eq!(title(), "Subscriptions of your personal channel");
    assert_eq!(title(), "Subscriptions");
    assert_eq!(title(), "Subscriptions");
    let mut other = youtube::signed_jar();
    other[0].value = "another".into();
    set(YoutubeAccount::Cookies(other.clone()));
    assert_eq!(title(), "Subscriptions");
    // A private session leaves nothing of it.
    set(YoutubeAccount::Private);
    let refused = player.get("/v1/browse?node=youtube.subscriptions", &token);
    assert_ne!(refused.status, 200);
    set(YoutubeAccount::Cookies(other));
    assert_eq!(title(), "Subscriptions");

    let sent: Vec<Option<String>> = site
        .finish()
        .into_iter()
        .filter(|request| request.target != "/")
        .map(|request| {
            let header = request.headers.split("x-goog-pageid: ").nth(1)?;
            Some(header.lines().next()?.to_owned())
        })
        .collect();
    let brand = |last: &str| Some(format!("10000000000000000000{last}"));
    assert_eq!(sent, [None, brand("1"), brand("1"), brand("2"), brand("2")]);
}

#[test]
fn a_player_without_youtube_volume_or_windows_says_so_and_refuses_nothing_loudly() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    let roles = |player: &Player| -> Vec<String> {
        let top = player.get("/v1/browse", &token).json();
        let items = top["items"].as_array().unwrap().clone();
        items
            .iter()
            .map(|item| item["role"].as_str().unwrap().to_owned())
            .collect()
    };
    let capabilities =
        |player: &Player| player.get("/v1/info", &token).json()["capabilities"].clone();
    let whole = json!([
        "browse",
        "search",
        "play",
        "transport",
        "volume",
        "fullscreen"
    ]);
    assert_eq!(capabilities(&player), whole);
    assert!(roles(&player).contains(&"subscriptions".to_owned()));

    *player.shell.features.lock().unwrap() = HostFeatures {
        youtube: false,
        volume: false,
        fullscreen: false,
        tracks: false,
        users: false,
    };
    assert_eq!(
        capabilities(&player),
        json!(["browse", "search", "play", "transport"])
    );
    assert_eq!(roles(&player), ["continue", "movies", "shows"]);
    let feed = player.get("/v1/browse?node=youtube.subscriptions", &token);
    assert_eq!(feed.status, 404);
    let search = player.get("/v1/search?source=youtube&q=space", &token);
    assert_eq!((search.status, search.code()), (503, "unavailable".into()));
    let video = json!({"id":"v","item":"youtube.video.dQw4w9WgXcQ"});
    assert_eq!(player.post("/v1/play", &token, &video).status, 404);
    assert!(player.shell.plays.lock().unwrap().is_empty());

    // An app from before this still shows a slider: nothing moves, nothing fails.
    let before = player.get("/v1/state", &token).json();
    for (id, action, value) in [
        ("a", "volume", json!(30)),
        ("b", "mute", json!(true)),
        ("c", "fullscreen", json!(true)),
    ] {
        let body = json!({"id":id,"action":action,"value":value});
        let answer = player.post("/v1/command", &token, &body);
        assert_eq!((answer.status, answer.json()), (200, before.clone()));
    }
    assert!(player.shell.commands.lock().unwrap().is_empty());
    player.post("/v1/command", &token, &json!({"id":"d","action":"pause"}));
    assert_eq!(*player.shell.commands.lock().unwrap(), [Command::Pause]);
}

#[test]
fn narrow_1667_continue_asks_resume_first_for_an_open_library() {
    let (client, calls) = library(&[], vec![root(1, "Films", "movies")], vec![page(vec![], 0)]);
    let _ = client.lock().unwrap().remote_continue();
    assert!(calls.join().unwrap()[2].line.contains("/UserItems/Resume"));
}

#[test]
fn a_phone_picks_a_track_of_what_plays_and_a_late_choice_picks_nothing() {
    use crate::playing_tracks::{PlayingTrack, PlayingTracks, TrackId};
    let player = Player::start();
    let token = player.pair(CLIENT);
    let film = |film: &str| {
        let track = |name: &str| PlayingTrack {
            id: TrackId::of(film, name),
            name: name.to_owned(),
        };
        let tracks = PlayingTracks {
            audio: vec![track("Russian"), track("English")],
            subtitles: vec![track("Off"), track("Hebrew")],
            audio_on: Some(track("Russian").id),
            subtitles_on: Some(track("Off").id),
            ..PlayingTracks::default()
        };
        HostState {
            status: PlaybackStatus::Paused,
            title: Some(film.to_owned()),
            tracks: Some(tracks),
            ..HostState::default()
        }
    };
    let pick = |id: &str, track: Value| {
        let body = json!({"id":id,"action":"track","value":track});
        player.post("/v1/command", &token, &body)
    };
    let commands = || std::mem::take(&mut *player.shell.commands.lock().unwrap());
    let info = || player.get("/v1/info", &token).json()["capabilities"].clone();

    // A player from before says nothing of tracks, and a command changes nothing there.
    *player.shell.state.lock().unwrap() = HostState {
        tracks: None,
        ..film("One")
    };
    let old = player.get("/v1/state", &token).json();
    assert!(old.get("tracks").is_none(), "{old}");
    assert!(!info().as_array().unwrap().contains(&json!("tracks")));
    let hebrew = TrackId::of("One", "Hebrew");
    let reply = pick("old", json!(hebrew));
    assert_eq!((reply.status, reply.json()), (200, old));
    assert!(commands().is_empty());

    player.shell.features.lock().unwrap().tracks = true;
    assert!(info().as_array().unwrap().contains(&json!("tracks")));
    *player.shell.state.lock().unwrap() = film("One");
    let tracks = player.get("/v1/state", &token).json()["tracks"].clone();
    assert_eq!(tracks["audio"][1]["name"], "English");
    assert_eq!(tracks["subtitles"][0]["name"], "Off");
    assert_eq!(tracks["audio_on"], tracks["audio"][0]["id"]);
    assert_eq!(pick("a", tracks["subtitles"][1]["id"].clone()).status, 200);
    assert_eq!(commands(), [Command::Track(hebrew)]);
    // The reply is what the player says, and not what was asked for.
    assert_eq!(pick("b", json!(hebrew)).json()["tracks"], tracks);
    assert_eq!(commands().len(), 1);
    // The same tap sent twice.
    pick("b", json!(hebrew));
    assert!(commands().is_empty());

    *player.shell.state.lock().unwrap() = film("Two");
    for (id, late) in [("c", "Hebrew"), ("d", "Off"), ("e", "English")] {
        let reply = pick(id, json!(TrackId::of("One", late)));
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json()["item"]["title"], "Two");
    }
    assert!(commands().is_empty());
    for wrong in [json!(3), json!("3"), Value::Null] {
        assert_eq!(pick("f", wrong).status, 400);
    }
}
