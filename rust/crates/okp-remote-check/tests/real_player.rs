//! The test phone against the real player of `okp-core`, and the same steps
//! against the test player: an app that is right for one is right for the other.
mod common;

use common::Player;
use okp_core::jellyfin::Jellyfin;
use okp_core::remote::{
    Command, HostState, PairingPrompt, PlayRequest, PlayerInfo, RemoteHost, RemoteOptions,
    RemoteProfile, RemoteServer, YoutubeAccount,
};
use okp_remote_check::phone::{Answer, Ask, Channel, Failure, Phone, Signature};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Shell {
    code: Mutex<String>,
    library: Mutex<Option<Arc<Mutex<Jellyfin>>>>,
    plays: Mutex<Vec<PlayRequest>>,
}

impl RemoteHost for Shell {
    fn player(&self) -> PlayerInfo {
        PlayerInfo {
            name: "Desk".into(),
            platform: "linux".into(),
            version: "1".into(),
        }
    }
    fn addresses(&self) -> Vec<Ipv4Addr> {
        vec![Ipv4Addr::new(192, 168, 7, 9)]
    }
    fn private_session(&self) -> bool {
        false
    }
    fn state(&self) -> HostState {
        HostState::default()
    }
    fn command(&self, _: Command) {}
    fn play(&self, request: PlayRequest) {
        self.plays.lock().unwrap().push(request);
    }
    fn show_pairing(&self, prompt: PairingPrompt) {
        *self.code.lock().unwrap() = prompt.code;
    }
    fn hide_pairing(&self, _: &str) {}
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        self.library.lock().unwrap().clone()
    }
    fn youtube_account(&self) -> YoutubeAccount {
        YoutubeAccount::SignedOut
    }
}

/// A new real player. The code on its screen comes from the shell.
struct Real {
    shell: Arc<Shell>,
    server: RemoteServer,
    _directory: tempfile::TempDir,
}

impl Real {
    fn start() -> Self {
        Self::with(tempfile::tempdir().unwrap())
    }

    /// Over the files that are already in the directory.
    fn with(directory: tempfile::TempDir) -> Self {
        let profile = Arc::new(RemoteProfile::open(directory.path()).unwrap());
        let shell = Arc::new(Shell::default());
        let options = RemoteOptions {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            ..RemoteOptions::default()
        };
        let host = Arc::clone(&shell) as Arc<dyn RemoteHost>;
        let server = RemoteServer::start(host, profile, options).unwrap();
        Self {
            shell,
            server,
            _directory: directory,
        }
    }

    fn address(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.server.port()).into()
    }

    fn code(&self) -> String {
        self.shell.code.lock().unwrap().clone()
    }
}

/// The way to a player that has no place for a moment. An address that never signed has four, and
/// the player takes one back only after its answer was read, so the next request can come first.
/// It is sent again here, like a person would, and only after a 503 `busy`: such a player has read
/// nothing, so nothing is done twice. Every other answer goes to the phone as it is. The phone
/// cannot do this itself: over TLS that refusal comes in the clear, and it sees a failed handshake.
fn with_patience(player: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for phone in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || carry(phone, player));
        }
    });
    address
}

/// One connection of the phone. An error ends it, and the phone tells of that.
fn carry(mut phone: TcpStream, player: SocketAddr) -> std::io::Result<()> {
    // All of a request in the clear, or the first message of a handshake.
    let mut first = vec![0; 64 * 1024];
    let count = phone.read(&mut first)?;
    let end = Instant::now() + Duration::from_secs(10);
    let (mut stream, answer) = loop {
        let mut stream = TcpStream::connect(player)?;
        stream.set_nodelay(true)?;
        stream.write_all(&first[..count])?;
        let mut answer = vec![0; 64 * 1024];
        let count = stream.read(&mut answer)?;
        answer.truncate(count);
        if !answer.starts_with(b"HTTP/1.1 503 ") {
            break (stream, answer);
        }
        stream.read_to_end(&mut answer)?;
        if !is_busy(&answer) || Instant::now() >= end {
            break (stream, answer);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    phone.set_nodelay(true)?;
    phone.write_all(&answer)?;
    let (mut from_phone, mut to_player) = (phone.try_clone()?, stream.try_clone()?);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_phone, &mut to_player);
        let _ = to_player.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut stream, &mut phone);
    let _ = phone.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

fn is_busy(answer: &[u8]) -> bool {
    let body = answer.windows(4).position(|end| end == b"\r\n\r\n");
    let body = body.and_then(|at| serde_json::from_slice::<Value>(&answer[at + 4..]).ok());
    body.is_some_and(|body| body["error"]["code"] == "busy")
}

/// The names of the fields, also inside objects, and the values a player may not
/// choose for itself.
fn shape(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let shaped = fields.iter().map(|(name, value)| {
                let fixed = [
                    "protocol",
                    "auth",
                    "secure",
                    "paired",
                    "code",
                    "attempts_left",
                ];
                let value = if fixed.contains(&name.as_str()) || name == "expires_in" {
                    value.clone()
                } else {
                    shape(value)
                };
                (name.clone(), value)
            });
            Value::Object(shaped.collect())
        }
        Value::Array(items) => items.first().map_or(json!([]), |item| json!([shape(item)])),
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "number".into(),
        Value::String(_) => "text".into(),
    }
}

/// Everything two phones see of a player, right and wrong, step by step.
fn visit(
    address: SocketAddr,
    mut code: impl FnMut(&Answer) -> String,
) -> Vec<(String, u16, Value)> {
    let mut seen = Vec::new();
    let mut note = |what: &str, answer: Answer| {
        seen.push((what.to_owned(), answer.status, shape(&answer.json)));
    };
    let refused = |result: Result<Answer, Failure>| match result {
        Err(Failure::Refused(answer)) => answer,
        other => panic!("{other:?}"),
    };
    let mut phone = Phone::new(address);
    phone.insist = true;
    let (tls, plain) = (Some(Channel::Tls), Some(Channel::Plain));
    for (what, channel) in [("open info", plain), ("info over TLS", tls)] {
        let ask = Ask {
            channel,
            ..Ask::get("/v1/info")
        };
        note(what, phone.ask(&ask).unwrap());
    }
    let empty = json!({});
    for channel in [tls, plain] {
        for target in [
            "/v1/pair",
            "/v1/pair/confirm",
            "/v1/pair/cancel",
            "/v2/pair",
            "/v2/pair/login",
            "/v2/pair/finish",
            "/v2/pair/cancel",
            "/v2/else",
            "/v1/else",
            "/v1/state",
            "/v1/info",
            "/else",
        ] {
            for body in [None, Some(&empty)] {
                let answer = phone.ask(&Ask {
                    target,
                    body,
                    channel,
                    ..Ask::default()
                });
                note(&format!("{channel:?} {target} {body:?}"), answer.unwrap());
            }
        }
    }
    let bad = json!({"client_id":"nobody","client_name":"Phone"});
    note("no uuid", phone.post("/v2/pair", &bad).unwrap());

    // Two pairings fail, the third holds.
    let first = phone.pair("Phone").unwrap();
    note("pair", first.clone());
    note("busy", refused(Phone::new(address).pair("Phone")));
    let id = first.json["pairing_id"].as_str().unwrap().to_owned();
    let right = code(&first);
    let wrong = if right == "BBBBBB" {
        "CCCCCC"
    } else {
        "BBBBBB"
    };
    assert!(matches!(phone.login(wrong), Err(Failure::WrongCode { .. })));
    let broken = json!({"pairing_id":id,"ke1":"AAAA"});
    note(
        "a broken KE1",
        phone.post("/v2/pair/login", &broken).unwrap(),
    );
    note(
        "KE3 without KE2",
        phone.send_ke3(&id, "AAAA", None).unwrap(),
    );
    note("KE2", phone.login(&right).unwrap());
    let old = phone.ke3().unwrap();
    note("a broken KE3", phone.send_ke3(&id, "AAAA", None).unwrap());
    note("its KE2 is spent", phone.send_ke3(&id, &old, None).unwrap());
    note("KE2 again", phone.login(&right).unwrap());
    note("the last KE2", phone.login(&right).unwrap());
    note("a sixth", refused(phone.login(&right)));

    let second = phone.pair("Phone").unwrap();
    phone.login(&code(&second)).unwrap();
    let id = second.json["pairing_id"].as_str().unwrap().to_owned();
    note(
        "KE3 of another pairing",
        phone.send_ke3(&id, &old, None).unwrap(),
    );
    note("cancel", phone.cancel().unwrap());
    note("cancelled", phone.send_ke3(&id, &old, None).unwrap());

    let third = phone.pair("Phone").unwrap();
    phone.login(&code(&third)).unwrap();
    let ke3 = phone.ke3().unwrap();
    note("finish", phone.finish().unwrap());
    let id = third.json["pairing_id"].as_str().unwrap();
    note("KE3 again", phone.send_ke3(id, &ke3, None).unwrap());

    note("paired info", phone.get("/v1/info").unwrap());
    note("state", phone.get("/v1/state").unwrap());
    note(
        "command",
        phone
            .post(
                "/v1/command",
                &json!({"id":"a","action":"mute","value":true}),
            )
            .unwrap(),
    );
    note(
        "no command",
        phone
            .post("/v1/command", &json!({"id":"b","action":"dance"}))
            .unwrap(),
    );
    note(
        "no item",
        phone
            .post("/v1/play", &json!({"id":"c","item":"x"}))
            .unwrap(),
    );
    for target in [
        "/v1/browse?node=x",
        "/v1/artwork?id=x",
        "/v1/artwork",
        "/v1/search?source=x&q=x",
        "/v1/search?source=jellyfin",
        "/v1/play",
        "/v1/unpair",
        "/v1/else",
    ] {
        note(target, phone.get(target).unwrap());
    }
    note("a POST to state", phone.post("/v1/state", &empty).unwrap());
    let state = || Ask::get("/v1/state");
    let foreign = Some(okp_pairing::Fingerprint::from_bytes(&[7; 32]));
    let (old, new) = (Some(Signature::Version1), Some(Signature::Version2));
    for (what, ask) in [
        (
            "version 1 over TLS",
            Ask {
                signature: old,
                ..state()
            },
        ),
        (
            "version 1 in the clear",
            Ask {
                channel: plain,
                signature: old,
                ..state()
            },
        ),
        (
            "version 2 in the clear",
            Ask {
                channel: plain,
                signature: new,
                ..state()
            },
        ),
        (
            "foreign certificate",
            Ask {
                fingerprint: foreign,
                ..state()
            },
        ),
        (
            "unknown phone",
            Ask {
                client_id: Some("x"),
                ..state()
            },
        ),
        (
            "wrong key",
            Ask {
                wrong_key: true,
                ..state()
            },
        ),
        (
            "wrong key for info",
            Ask {
                wrong_key: true,
                ..Ask::get("/v1/info")
            },
        ),
        (
            "bare key",
            Ask {
                signature: Some(Signature::Bearer),
                ..state()
            },
        ),
        (
            "too late",
            Ask {
                ahead: -100,
                ..state()
            },
        ),
        (
            "too early",
            Ask {
                ahead: 100,
                ..state()
            },
        ),
        (
            "too early for info",
            Ask {
                ahead: 100,
                ..Ask::get("/v1/info")
            },
        ),
        (
            "once",
            Ask {
                ahead: 1,
                ..state()
            },
        ),
        (
            "twice",
            Ask {
                repeat: true,
                ..state()
            },
        ),
    ] {
        note(what, phone.ask(&ask).unwrap());
    }
    note("unpair", phone.post("/v1/unpair", &empty).unwrap());
    note("unpaired", phone.get("/v1/state").unwrap());
    seen
}

#[test]
fn only_a_busy_player_is_asked_again() {
    let (busy, full) = ((503, "busy"), (503, "full"));
    for (answers, asked) in [
        (vec![busy, busy, (200, "")], 3),
        (vec![full, (200, "")], 1),
        (vec![(404, "busy"), (200, "")], 1),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let player = listener.local_addr().unwrap();
        let last = answers[asked - 1];
        let seen = Arc::new(Mutex::new(0));
        let count = Arc::clone(&seen);
        std::thread::spawn(move || {
            for ((status, code), stream) in answers.into_iter().zip(listener.incoming()) {
                let mut stream = stream.unwrap();
                *count.lock().unwrap() += 1;
                read_target(&mut stream);
                let body = json!({"error":{"code":code}}).to_string();
                let length = body.len();
                let reply =
                    format!("HTTP/1.1 {status} Answer\r\nContent-Length: {length}\r\n\r\n{body}");
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let ask = Ask {
            channel: Some(Channel::Plain),
            ..Ask::get("/v1/info")
        };
        let answer = Phone::new(with_patience(player)).ask(&ask).unwrap();
        assert_eq!((answer.status, answer.code()), last);
        assert_eq!(*seen.lock().unwrap(), asked, "{last:?}");
    }
}

#[test]
fn the_test_player_answers_like_the_real_one() {
    let real = Real::start();
    let real = visit(with_patience(real.address()), |_| real.code());
    let mut player = Player::start(json!({"youtube":"signed_out"}));
    let test = visit(player.address(), |asked| player.code(asked));
    assert_eq!(real.len(), test.len());
    let differ: Vec<_> = real
        .iter()
        .zip(&test)
        .filter(|(real, test)| real != test)
        .collect();
    assert!(differ.is_empty(), "(real, test): {differ:#?}");
}

#[test]
fn both_refuse_the_same_requests_before_they_look_at_a_route() {
    let real = Real::start();
    let player = Player::start(json!({}));
    let ask = |address: SocketAddr, request: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        let _ = stream.write_all(request.as_bytes());
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        let (head, body) = reply.split_once("\r\n\r\n").expect("a reply");
        let body: Value = serde_json::from_str(body).unwrap();
        (
            head.split(' ').nth(1).unwrap().to_owned(),
            body["error"]["code"].clone(),
        )
    };
    let long = format!(
        "GET /v1/info HTTP/1.1\r\nHost: localhost\r\nX: {}\r\n\r\n",
        "a".repeat(70_000)
    );
    for (request, code) in [
        (
            "GET /v1/info HTTP/1.1\r\nHost: localhost\r\nOrigin: null\r\n\r\n",
            "origin",
        ),
        (
            "GET /v1/info HTTP/1.1\r\nHost: player.example.com\r\n\r\n",
            "host",
        ),
        ("GET /v1/info HTTP/1.1\r\n\r\n", "host"),
        (
            "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}",
            "content_type",
        ),
        (
            "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\n\r\n",
            "length_required",
        ),
        (
            "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n",
            "length_required",
        ),
        (
            "POST /v1/pair HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99999\r\n\r\n",
            "too_large",
        ),
        ("nonsense\r\n\r\n", "bad_request"),
        (&long, "too_large"),
    ] {
        let answer = ask(real.address(), request);
        assert_eq!(answer.1, code, "{}", &request[..40.min(request.len())]);
        assert_eq!(ask(player.address(), request), answer);
    }
}

/// Check 20 of the design, with a phone from before the update.
#[test]
fn a_phone_with_a_token_needs_one_pairing_and_the_token_is_over() {
    // As the player before the update has written it.
    let client = "6a3c0a53-5d0f-4c53-a3a3-1f0d8a2f7a01";
    let phones = json!({
        "version": 1, "id": "5f0c1f6e-3f55-4c1b-9d0e-2a7a4f0b9c11",
        "phones": [{
            "id": client, "name": "Phone", "created": 1, "last_seen": 1,
            "token_sha256": okp_core::sha256sums::sha256_hex(b"secret"),
        }],
    });
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("phones.json"), phones.to_string()).unwrap();
    let real = Real::with(directory);
    let mut phone = Phone::new(real.address());
    phone.set_client_id(client);
    phone.use_token("secret").unwrap();
    assert_eq!(
        (phone.version(), phone.get("/v1/state").unwrap().status),
        (Some(1), 200)
    );
    let mut old = Phone::new(real.address());
    old.set_client_id(phone.client_id());
    old.use_token("secret").unwrap();
    phone.pair_with("Phone", |_| real.code()).unwrap();
    assert_eq!(
        (phone.version(), phone.get("/v1/state").unwrap().status),
        (Some(2), 200)
    );
    assert_eq!(old.get("/v1/state").unwrap().code(), "unpaired");
}

/// Check 3, against the real player, and 21.
#[test]
fn neither_a_relay_nor_silent_connections_get_in_the_way_of_the_real_player() {
    let real = Real::start();
    let relay = Player::start(json!({"relay":real.address().to_string()}));
    let mut phone = Phone::new(relay.address());
    phone.pair("Phone").unwrap();
    assert!(matches!(
        phone.login(&real.code()),
        Err(Failure::WrongCode { .. })
    ));
    phone.cancel().unwrap();
    phone.move_to(real.address());
    phone.pair_with("Phone", |_| real.code()).unwrap();
    phone.trust_any = true;
    phone.move_to(relay.address());
    assert_eq!(phone.get("/v1/state").unwrap().code(), "unpaired");
    phone.move_to(real.address());
    // An address where no paired phone has signed yet gets four connections in all,
    // so the phone has to be a known one before the silent ones come.
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    let mut silent = Phone::new(real.address());
    silent.hold(6, Channel::Tls, false).unwrap();
    for _ in 0..5 {
        assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    }
}

const OPEN: &str = "00000000000000000000000000000002";
const CLOSED: &str = "00000000000000000000000000000003";

/// A Jellyfin server with two libraries of shows, each with one show and one episode, until it
/// refuses the account one of them. Returns its address and the switch.
fn two_libraries() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let refuses = Arc::new(AtomicBool::new(false));
    let refused = Arc::clone(&refuses);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let target = read_target(&mut stream);
            let (status, body) = library_answer(&target, refused.load(Ordering::SeqCst));
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (address, refuses)
}

/// The target of one request, whose body is read and forgotten.
fn read_target(stream: &mut TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; length]).unwrap();
    first.split(' ').nth(1).unwrap_or_default().to_owned()
}

fn library_answer(target: &str, refuses: bool) -> (u16, Value) {
    let page = |rows: Vec<Value>| (200, json!({"TotalRecordCount":rows.len(),"Items":rows}));
    let show = |library: &str| format!("{}0", &library[1..]);
    let episode = |library: &str| format!("{}5", &library[1..]);
    if target.contains("/Users/AuthenticateByName") {
        let user = "00000000-0000-0000-0000-000000000021";
        return (
            200,
            json!({"User":{"Name":"Viewer","Id":user},"ServerId":user,"AccessToken":"private-token"}),
        );
    }
    if target.contains("/Users/Me") {
        let user = "00000000-0000-0000-0000-000000000021";
        return (200, json!({"Id":user,"Name":"Viewer"}));
    }
    if target.contains("/UserViews") {
        let view = |id: &str, name: &str| json!({"Id":id,"Name":name,"Type":"CollectionFolder","CollectionType":"tvshows"});
        return page(vec![view(CLOSED, "Closed"), view(OPEN, "Open")]);
    }
    for (library, name) in [(CLOSED, "Closed"), (OPEN, "Open")] {
        if target.contains(&format!("parentId={library}")) {
            if library == CLOSED && refuses {
                // The text and the status of a real server.
                let refusal = "Viewer is not permitted to access Library Closed.";
                return (401, refusal.into());
            }
            return page(vec![json!({"Id":show(library),"ParentId":library,
                "Name":format!("{name} show"),"Type":"Series"})]);
        }
        if target.contains(&format!("parentId={}", show(library))) {
            return page(vec![json!({"Id":episode(library),"ParentId":show(library),
                "Name":format!("{name} episode"),"Type":"Episode"})]);
        }
    }
    page(Vec::new())
}

/// A phone searches, opens and plays while the server refuses one of two libraries (#1645).
#[test]
fn a_refused_library_leaves_a_phone_the_other_one() {
    let (address, refuses) = two_libraries();
    let mut client = Jellyfin::default();
    for request in [
        json!({"action":"login","server":address,"username":"a","password":"b"}),
        json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
    ] {
        let reply = client.request(request.to_string().as_bytes());
        assert!(reply["error"].is_null(), "{reply}");
    }
    let real = Real::start();
    *real.shell.library.lock().unwrap() = Some(Arc::new(Mutex::new(client)));
    let mut phone = Phone::new(real.address());
    phone.pair_with("Phone", |_| real.code()).unwrap();

    let items = |answer: Answer| -> Vec<(String, String)> {
        assert_eq!(answer.status, 200, "{}", answer.json);
        let items = answer.json["items"].as_array().unwrap().iter();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        items
            .map(|item| (text(&item["title"]), text(&item["id"])))
            .collect()
    };
    let titles = |items: &[(String, String)]| -> Vec<String> {
        items.iter().map(|(title, _)| title.clone()).collect()
    };
    let search = "/v1/search?source=jellyfin&q=show";
    let before = items(phone.get(search).unwrap());
    assert_eq!(titles(&before), ["Closed show", "Open show"]);
    let node = |id: &str| format!("/v1/browse?node={id}");
    let closed_episode = items(phone.get(&node(&before[0].1)).unwrap());
    let open_episode = items(phone.get(&node(&before[1].1)).unwrap());
    assert_eq!(titles(&closed_episode), ["Closed episode"]);

    refuses.store(true, Ordering::SeqCst);
    assert_eq!(titles(&items(phone.get(search).unwrap())), ["Open show"]);
    // The phone still shows what the first answers listed.
    assert_eq!(phone.get(&node(&before[0].1)).unwrap().status, 404);
    let mut play = |id: &str, item: &str| {
        let play = json!({"id":id,"item":item});
        phone.post("/v1/play", &play).unwrap().status
    };
    assert_eq!(play("one", &closed_episode[0].1), 404);
    assert_eq!(play("two", &open_episode[0].1), 202);
    assert_eq!(real.shell.plays.lock().unwrap().len(), 1);

    refuses.store(false, Ordering::SeqCst);
    let after = items(phone.get(search).unwrap());
    assert_eq!(titles(&after), ["Closed show", "Open show"]);
    let episode = items(phone.get(&node(&after[0].1)).unwrap());
    assert_eq!(titles(&episode), ["Closed episode"]);
}
