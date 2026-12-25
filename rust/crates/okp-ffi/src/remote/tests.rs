//! The C ABI as a shell uses it, with a phone on loopback.
use super::*;
use crate::{okp_jellyfin_free, okp_jellyfin_new, okp_string_free};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(10);

unsafe extern "C" fn ring(ctx: *mut c_void) {
    let bell = unsafe { &*ctx.cast::<mpsc::Sender<()>>() };
    let _ = bell.send(());
}

fn text(value: &Value) -> CString {
    CString::new(value.to_string()).unwrap()
}

fn take(document: *mut c_char) -> Option<String> {
    if document.is_null() {
        return None;
    }
    let owned = unsafe { CStr::from_ptr(document) }
        .to_str()
        .unwrap()
        .to_owned();
    unsafe { okp_string_free(document) };
    Some(owned)
}

fn json_of(document: *mut c_char) -> Value {
    serde_json::from_str(&take(document).unwrap()).unwrap()
}

struct Player {
    remote: *mut OkpRemote,
    // The wakeup holds its address.
    _bell: Box<mpsc::Sender<()>>,
    rings: mpsc::Receiver<()>,
    directory: tempfile::TempDir,
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { okp_remote_free(self.remote) };
    }
}

impl Player {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let remote = create(directory.path());
        let (bell, rings) = mpsc::channel();
        let bell = Box::new(bell);
        unsafe {
            okp_remote_set_wakeup(
                remote,
                Some(ring),
                ptr::from_ref::<mpsc::Sender<()>>(&bell).cast_mut().cast(),
            );
        }
        Self {
            remote,
            _bell: bell,
            rings,
            directory,
        }
    }

    fn started() -> Self {
        let player = Self::new();
        assert!(unsafe { okp_remote_start(player.remote, ptr::null_mut(), 0) });
        player
    }

    fn status(&self) -> Value {
        json_of(unsafe { okp_remote_status(self.remote) })
    }

    fn port(&self) -> u16 {
        u16::try_from(self.status()["port"].as_u64().unwrap()).unwrap()
    }

    /// Waits for the wakeup, as the shell does.
    fn events(&self) -> Vec<Value> {
        self.rings.recv_timeout(WAIT).expect("the wakeup rings");
        self.drain()
    }

    fn drain(&self) -> Vec<Value> {
        json_of(unsafe { okp_remote_drain_events(self.remote) })
            .as_array()
            .unwrap()
            .clone()
    }

    fn publish(&self, state: &Value) -> bool {
        unsafe { okp_remote_publish(self.remote, text(state).as_ptr()) }
    }

    fn pair(&self) -> String {
        let phone = json!({"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01","client_name":"Phone","method":"code"});
        let (status, asked) = ask(self.port(), "/v1/pair", "", Some(&phone)).unwrap();
        assert_eq!(status, 202);
        let events = self.events();
        let shown = &events[0]["show_pairing"];
        assert_eq!(shown["client_name"], "Phone");
        assert_eq!(shown["pairing_id"], asked["pairing_id"]);
        let answer = json!({"pairing_id":asked["pairing_id"],"code":shown["code"]});
        let (status, reply) = ask(self.port(), "/v1/pair/confirm", "", Some(&answer)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            self.events(),
            [json!({"hide_pairing":{"pairing_id":asked["pairing_id"]}})]
        );
        reply["token"].as_str().unwrap().to_owned()
    }
}

fn create(directory: &std::path::Path) -> *mut OkpRemote {
    let config = json!({"directory":directory.join("remote"),"name":"Desk","platform":"macos",
        "version":"1.2.3","address":"127.0.0.1","port":0});
    let remote = unsafe { okp_remote_new(text(&config).as_ptr()) };
    assert!(!remote.is_null());
    remote
}

/// Signs as a phone does once it has a token. `None` when the player closes the
/// connection without a word.
fn ask(port: u16, path: &str, token: &str, body: Option<&Value>) -> Option<(u16, Value)> {
    if token.is_empty() {
        return send(port, path, "", body);
    }
    let (_, info) = send(port, "/v1/info", "", None)?;
    let value = okp_core::remote::phone_authorization(
        &info,
        "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01",
        token,
        if body.is_some() { "POST" } else { "GET" },
        path,
        body.map(Value::to_string).unwrap_or_default().as_bytes(),
    );
    send(port, path, &format!("Authorization: {value}\r\n"), body)
}

fn send(port: u16, path: &str, auth: &str, body: Option<&Value>) -> Option<(u16, Value)> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let (method, kind) = match body {
        Some(_) => ("POST", "Content-Type: application/json\r\n"),
        None => ("GET", ""),
    };
    let body = body.map(Value::to_string).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: okplayer.local\r\n{auth}{kind}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(request.as_bytes());
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    let (head, body) = reply.split_once("\r\n\r\n")?;
    Some((
        head.split(' ').nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap(),
    ))
}

#[test]
fn null_handles_and_refused_documents_do_nothing() {
    unsafe {
        assert!(okp_remote_new(ptr::null()).is_null());
        assert!(okp_remote_new(c"{}".as_ptr()).is_null());
        assert!(okp_remote_new(c"\xff".as_ptr()).is_null());
        okp_remote_free(ptr::null_mut());
        okp_remote_stop(ptr::null());
        okp_remote_set_private(ptr::null(), true);
        okp_remote_set_jellyfin(ptr::null(), ptr::null());
        okp_remote_set_youtube_cookies(ptr::null(), ptr::null());
        okp_remote_cancel_pairing(ptr::null(), ptr::null());
        okp_remote_set_wakeup(ptr::null(), Some(ring), ptr::null_mut());
        assert!(!okp_remote_publish(ptr::null(), c"{}".as_ptr()));
        assert!(!okp_remote_set_presence(ptr::null(), c"{}".as_ptr()));
        assert!(okp_remote_status(ptr::null()).is_null());
        assert!(okp_remote_phones(ptr::null()).is_null());
        assert_eq!(
            take(okp_remote_drain_events(ptr::null())).as_deref(),
            Some("[]")
        );
        assert!(take(okp_remote_remove_phone(ptr::null(), ptr::null())).is_some());
        assert!(okp_remote_settings(ptr::null()).is_null());
        assert!(take(okp_remote_edit_settings(ptr::null(), ptr::null())).is_some());
        let mut buffer = [1 as c_char; 64];
        assert!(!okp_remote_start(
            ptr::null(),
            buffer.as_mut_ptr(),
            buffer.len()
        ));
        assert_eq!(
            CStr::from_ptr(buffer.as_ptr()).to_str().unwrap(),
            "Remote control is unavailable."
        );

        let player = Player::new();
        assert!(!okp_remote_publish(player.remote, ptr::null()));
        assert!(!player.publish(&json!({"status":"dancing"})));
        assert!(!okp_remote_set_presence(
            player.remote,
            c"{\"addresses\":[\"no\"]}".as_ptr()
        ));
        okp_remote_cancel_pairing(player.remote, ptr::null());
        okp_remote_cancel_pairing(player.remote, c"none".as_ptr());
        // Looking wrote nothing.
        assert_eq!(json_of(okp_remote_phones(player.remote)), json!([]));
        assert!(player.status()["port"].is_null());
        assert!(!player.directory.path().join("remote").exists());
    }
}

#[test]
fn a_phone_pairs_reads_the_published_state_and_its_wishes_are_drained() {
    let player = Player::new();
    assert!(player.publish(
        &json!({"status":"paused","title":"Film","media":"/films/a.mkv",
        "source":3,"position":12.5,"duration":90.0,"volume":70.0,"can_seek":true})
    ));
    unsafe {
        assert!(okp_remote_set_presence(
            player.remote,
            c"{\"name\":\"Study\",\"addresses\":[\"192.168.7.9\",\"203.0.113.5\"]}".as_ptr()
        ));
        assert!(okp_remote_start(player.remote, ptr::null_mut(), 0));
        assert!(okp_remote_start(player.remote, ptr::null_mut(), 0));
    }
    let status = player.status();
    assert_eq!(status["addresses"], json!(["192.168.7.9"]));
    assert_eq!(status["service"]["type"], "_okplayer._tcp");
    assert_eq!(status["service"]["txt"][2], "platform=macos");

    let token = player.pair();
    let (_, info) = ask(player.port(), "/v1/info", &token, None).unwrap();
    assert_eq!(
        (&info["name"], &info["version"], &info["paired"]),
        (&json!("Study"), &json!("1.2.3"), &json!(true))
    );
    assert_eq!(info["addresses"][0]["host"], "192.168.7.9");
    let (_, state) = ask(player.port(), "/v1/state", &token, None).unwrap();
    assert_eq!(
        (&state["status"], &state["item"]["title"], &state["volume"]),
        (&json!("paused"), &json!("Film"), &json!(70))
    );

    let seek = json!({"id":"a","action":"seek","value":30});
    assert_eq!(
        ask(player.port(), "/v1/command", &token, Some(&seek))
            .unwrap()
            .0,
        200
    );
    let video = json!({"id":"b","item":"youtube.video.dQw4w9WgXcQ","start":"beginning"});
    assert_eq!(
        ask(player.port(), "/v1/play", &token, Some(&video))
            .unwrap()
            .0,
        202
    );
    let events = player.events();
    assert_eq!(
        events[0],
        json!({"command":{"action":"seek","value":30.0}}),
        "in the order they came"
    );
    let play = &events[1]["play"];
    assert_eq!(
        (&play["media"]["source"], &play["resume"]),
        (&json!("youtube"), &json!(false))
    );
    assert!(player.drain().is_empty());

    let phones = json_of(unsafe { okp_remote_phones(player.remote) });
    assert_eq!(phones[0]["name"], "Phone");
    let id = CString::new(phones[0]["id"].as_str().unwrap()).unwrap();
    assert!(unsafe { okp_remote_remove_phone(player.remote, id.as_ptr()) }.is_null());
    assert_eq!(
        ask(player.port(), "/v1/state", &token, None).unwrap().0,
        401
    );
}

#[test]
fn a_shell_names_what_its_player_lacks() {
    let directory = tempfile::tempdir().unwrap();
    let config = json!({"directory":directory.path().join("remote"),"name":"TV","platform":"tvos",
        "version":"1","address":"127.0.0.1","port":0,"features":{"volume":false,"youtube":false}});
    let remote = unsafe { okp_remote_new(text(&config).as_ptr()) };
    assert!(unsafe { okp_remote_start(remote, ptr::null_mut(), 0) });
    let status = json_of(unsafe { okp_remote_status(remote) });
    let port = u16::try_from(status["port"].as_u64().unwrap()).unwrap();
    assert_eq!(status["service"]["txt"][2], "platform=tvos");
    let (_, info) = ask(port, "/v1/info", "", None).unwrap();
    assert_eq!(
        info["capabilities"],
        json!(["browse", "search", "play", "transport", "fullscreen"])
    );
    unsafe { okp_remote_free(remote) };
}

#[test]
fn cancelling_on_the_player_ends_the_pairing() {
    let player = Player::started();
    let phone = json!({"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01","client_name":"Phone"});
    let (_, asked) = ask(player.port(), "/v1/pair", "", Some(&phone)).unwrap();
    assert_eq!(player.events().len(), 1);
    let id = CString::new(asked["pairing_id"].as_str().unwrap()).unwrap();
    unsafe { okp_remote_cancel_pairing(player.remote, id.as_ptr()) };
    let answer = json!({"pairing_id":asked["pairing_id"],"code":"000000"});
    let (status, _) = ask(player.port(), "/v1/pair/confirm", "", Some(&answer)).unwrap();
    assert_eq!(status, 410);
}

#[test]
fn a_private_session_silences_the_server_at_once_and_a_restart_keeps_the_phones() {
    let player = Player::started();
    let token = player.pair();
    unsafe { okp_remote_set_private(player.remote, true) };
    assert_eq!(ask(player.port(), "/v1/info", "", None), None);
    unsafe { okp_remote_set_private(player.remote, false) };
    assert!(ask(player.port(), "/v1/info", "", None).is_some());

    // A code on the screen when the server stops: its event is void.
    let phone = json!({"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c02","client_name":"Other"});
    ask(player.port(), "/v1/pair", "", Some(&phone)).unwrap();
    let port = player.port();
    unsafe { okp_remote_stop(player.remote) };
    assert!(player.drain().is_empty());
    assert!(player.status()["port"].is_null());
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());

    assert!(unsafe { okp_remote_start(player.remote, ptr::null_mut(), 0) });
    let (status, _) = ask(player.port(), "/v1/state", &token, None).unwrap();
    assert_eq!(status, 200);
}

#[test]
fn a_second_player_with_the_same_settings_says_why_it_does_not_start() {
    let player = Player::started();
    let second = create(player.directory.path());
    let mut buffer = [0 as c_char; 160];
    unsafe {
        assert!(!okp_remote_start(second, buffer.as_mut_ptr(), buffer.len()));
        assert_eq!(
            CStr::from_ptr(buffer.as_ptr()).to_str().unwrap(),
            "Another OK Player with the same settings is running."
        );
        okp_remote_free(second);
    }
}

#[test]
fn the_library_client_is_shared_and_never_kept_alive() {
    let player = Player::started();
    let token = player.pair();
    let client = okp_jellyfin_new();
    let browse = || {
        ask(
            player.port(),
            "/v1/browse?node=jellyfin.movies",
            &token,
            None,
        )
        .unwrap()
    };
    unsafe {
        okp_remote_set_jellyfin(player.remote, client);
        assert_eq!(Arc::strong_count(&(*client).client), 1);
        assert_eq!(browse().0, 503, "nobody is signed in");
        let shared = Arc::downgrade(&(*client).client);
        okp_jellyfin_free(client);
        assert!(shared.upgrade().is_none());
        assert_eq!(browse().1["error"]["code"], "unavailable");
        okp_remote_set_jellyfin(player.remote, ptr::null());
    }
}

#[test]
fn cookies_reach_the_server_only_outside_a_private_session() {
    let player = Player::new();
    let shell = unsafe { &(*player.remote).shell };
    let host = Host {
        shell: Arc::clone(shell),
        features: HostFeatures::default(),
        stopped: AtomicBool::new(false),
    };
    assert!(matches!(host.youtube_account(), YoutubeAccount::SignedOut));
    let cookies = json!([{"name":"SAPISID","value":"v","domain":".youtube.com","path":"/",
        "secure":true,"http_only":false,"expires":null}]);
    unsafe { okp_remote_set_youtube_cookies(player.remote, text(&cookies).as_ptr()) };
    assert!(matches!(host.youtube_account(), YoutubeAccount::Cookies(list) if list.len() == 1));
    unsafe { okp_remote_set_private(player.remote, true) };
    assert!(matches!(host.youtube_account(), YoutubeAccount::Private));
    unsafe {
        okp_remote_set_private(player.remote, false);
        okp_remote_set_youtube_cookies(player.remote, ptr::null());
    }
    assert!(matches!(host.youtube_account(), YoutubeAccount::SignedOut));
}

#[test]
fn a_late_wakeup_hears_of_waiting_events_and_a_removed_one_hears_nothing() {
    let player = Player::started();
    unsafe { okp_remote_set_wakeup(player.remote, None, ptr::null_mut()) };
    let phone = json!({"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01","client_name":"Phone"});
    ask(player.port(), "/v1/pair", "", Some(&phone)).unwrap();
    assert!(player.rings.try_recv().is_err());
    unsafe {
        okp_remote_set_wakeup(
            player.remote,
            Some(ring),
            ptr::from_ref::<mpsc::Sender<()>>(&player._bell)
                .cast_mut()
                .cast(),
        );
    }
    assert_eq!(player.events().len(), 1);
}

#[test]
fn the_shared_settings_are_read_and_edited_in_place() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("settings.json");
    std::fs::write(&file, r#"{"version":1,"custom_shell":{"keep":true}}"#).unwrap();
    let path = CString::new(file.to_str().unwrap()).unwrap();
    let settings = || json_of(unsafe { okp_remote_settings(path.as_ptr()) });
    assert_eq!(settings(), json!({"enabled":false,"name":null}));
    let edit = |edit: Value| unsafe {
        take(okp_remote_edit_settings(
            path.as_ptr(),
            text(&edit).as_ptr(),
        ))
    };
    assert_eq!(edit(json!({"enabled":true,"name":"Desk"})), None);
    assert_eq!(settings(), json!({"enabled":true,"name":"Desk"}));
    assert_eq!(edit(json!({"name":""})), None);
    assert_eq!(settings(), json!({"enabled":true,"name":null}));
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["custom_shell"]["keep"], true);
    std::fs::write(&file, "broken").unwrap();
    assert!(edit(json!({"enabled":false})).is_some());
}

#[test]
fn settings_that_are_damaged_at_the_start_are_copied_and_can_be_edited() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("settings.json");
    std::fs::write(&file, "{ half").unwrap();
    let path = CString::new(file.to_str().unwrap()).unwrap();
    let settings = || json_of(unsafe { okp_remote_settings(path.as_ptr()) });
    assert_eq!(settings(), json!({"enabled":false,"name":null}));
    let edit = json!({"enabled":true});
    let refused = unsafe {
        take(okp_remote_edit_settings(
            path.as_ptr(),
            text(&edit).as_ptr(),
        ))
    };
    assert_eq!(refused, None);
    assert_eq!(settings(), json!({"enabled":true,"name":null}));
    let copy = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|found| *found != file)
        .expect("a copy");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "{ half");
}
