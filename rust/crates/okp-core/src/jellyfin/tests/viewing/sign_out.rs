//! #1875: the viewer signs out while the client waits for a server that says nothing.
use super::*;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// A server that says nothing to the `nth` request for `path` until it is let go.
struct Silent {
    url: String,
    calls: thread::JoinHandle<Vec<Request>>,
    asked: Receiver<()>,
    go: Sender<()>,
}

fn silent(replies: Vec<(u16, Vec<u8>, &'static str)>, path: &'static str, nth: usize) -> Silent {
    let (tell, asked) = channel();
    let (go, wait) = channel();
    let mut seen = 0;
    let (url, calls) = serve_with_hook(replies, move |request| {
        seen += usize::from(request.line.contains(path));
        if seen == nth && request.line.contains(path) {
            tell.send(()).unwrap();
            wait.recv_timeout(SERVER_WAIT).unwrap();
        }
    });
    Silent {
        url,
        calls,
        asked,
        go,
    }
}

fn begins(client: &Arc<Mutex<Jellyfin>>, payload: Value) -> thread::JoinHandle<Value> {
    let client = Arc::clone(client);
    thread::spawn(move || request(&mut client.lock().unwrap(), payload))
}

fn opens(stream: &Value) -> bool {
    direct::resume_pin(stream.as_str().unwrap()).is_some()
}

fn logouts(calls: &[Request]) -> usize {
    let logout = |call: &&Request| call.line.contains("/Sessions/Logout");
    calls.iter().filter(logout).count()
}

fn film() -> [(u16, Vec<u8>, &'static str); 2] {
    [(200, original(&["edit"]), ""), (206, vec![0], PROBE)]
}

/// The address ends at once. The last place is saved after that as it is without a sign-out, and the
/// server is told once.
#[test]
fn an_address_ends_while_the_server_is_silent_and_the_last_place_is_saved() {
    let mut said = Vec::new();
    for leaves in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = vec![(200, account(1), ""), (200, page(), "")];
        replies.extend(film());
        replies.extend([(200, page(), ""), (204, vec![], "")]);
        let server = silent(replies, "/Items?", 2);
        let client = Arc::new(Mutex::new(Jellyfin::default()));
        let sign_out = client.lock().unwrap().sign_out();
        let stream = {
            let client = &mut client.lock().unwrap();
            login(client, &server.url);
            request(client, scope(&dir, false));
            request(client, json!({"action":"history"}));
            request(client, json!({"action":"play","id":ID}))["stream"].clone()
        };
        assert!(opens(&stream));
        let reads = begins(&client, json!({"action":"history"}));
        server.asked.recv_timeout(SERVER_WAIT).unwrap();
        if leaves {
            sign_out.now();
        }
        assert_eq!(opens(&stream), !leaves, "the server still says nothing");
        server.go.send(()).unwrap();
        reads.join().unwrap();
        let client = &mut client.lock().unwrap();
        request(client, observe(&stream, 3190.0, false));
        said.push(request(client, observe(&stream, 3200.0, true)));
        request(client, json!({"action":"logout"}));
        assert_eq!(logouts(&server.calls.join().unwrap()), 1);
    }
    assert_eq!(said[0], json!({"saved":true}));
    assert_eq!(said[0], said[1]);
}

/// The request for an address waits for the server when the viewer signs out, or has not had its turn.
#[test]
fn an_address_that_comes_after_the_sign_out_opens_nothing() {
    let ways = [(false, false), (false, true), (true, false), (true, true)];
    for (waits_for_its_turn, leaves) in ways {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = vec![(200, account(1), ""), (200, page(), "")];
        let path = if waits_for_its_turn {
            "/Items?"
        } else {
            "/PlaybackInfo"
        };
        if waits_for_its_turn {
            replies.push((200, page(), ""));
        }
        // The file is not asked for any more after the sign-out.
        replies.extend(film().into_iter().take(2 - usize::from(leaves)));
        replies.push((204, vec![], ""));
        let server = silent(replies, path, if waits_for_its_turn { 2 } else { 1 });
        let client = Arc::new(Mutex::new(Jellyfin::default()));
        let sign_out = client.lock().unwrap().sign_out();
        {
            let client = &mut client.lock().unwrap();
            login(client, &server.url);
            request(client, scope(&dir, false));
            request(client, json!({"action":"history"}));
        }
        let play = json!({"action":"play","id":ID});
        let first = if waits_for_its_turn {
            json!({"action":"history"})
        } else {
            play.clone()
        };
        let first = begins(&client, first);
        server.asked.recv_timeout(SERVER_WAIT).unwrap();
        if leaves {
            sign_out.now();
        }
        server.go.send(()).unwrap();
        let mut reply = first.join().unwrap();
        if waits_for_its_turn {
            reply = request(&mut client.lock().unwrap(), play);
        }
        let stream = &reply["stream"];
        assert_eq!(!stream.is_null() && opens(stream), !leaves, "{reply}");
        assert_ne!(
            reply["expired"], true,
            "nobody has lost the account: {reply}"
        );
        request(&mut client.lock().unwrap(), json!({"action":"logout"}));
        assert_eq!(
            logouts(&server.calls.join().unwrap()),
            1,
            "{waits_for_its_turn}"
        );
    }
}

/// The viewer signs out while the sign-in waits for its server. The next sign-in is another one, also
/// when no `logout` came between: that is how a shell changes the account.
#[test]
fn a_sign_in_that_was_left_gives_nothing_out_and_the_next_one_does() {
    let dir = tempfile::tempdir().unwrap();
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.push(film()[0].clone());
    replies.extend([(204, vec![], ""), (200, account(1), ""), (200, page(), "")]);
    replies.extend(film());
    let server = silent(replies, "/AuthenticateByName", 1);
    let client = Arc::new(Mutex::new(Jellyfin::default()));
    let sign_out = client.lock().unwrap().sign_out();
    let sign_in =
        json!({"action":"login","server":server.url,"username":"Ada","password":"a secret"});
    let first = begins(&client, sign_in.clone());
    server.asked.recv_timeout(SERVER_WAIT).unwrap();
    let after = sign_out.now();
    server.go.send(()).unwrap();
    first.join().unwrap();
    let client = &mut client.lock().unwrap();
    let play = |client: &mut Jellyfin| {
        request(client, scope(&dir, false));
        request(client, json!({"action":"history"}));
        request(client, json!({"action":"play","id":ID}))
    };
    let reply = play(client);
    assert!(
        reply["stream"].is_null() || !opens(&reply["stream"]),
        "{reply}"
    );
    let mut next = sign_in;
    next["after"] = after.into();
    request(client, next);
    let reply = play(client);
    assert!(opens(&reply["stream"]), "{reply}");
    assert_eq!(logouts(&server.calls.join().unwrap()), 1);
}

/// A sign-in that was asked for before the sign-out and had no turn until then is left too.
#[test]
fn a_sign_in_knows_what_it_was_asked_after() {
    let leaves = SignOut::default();
    let before = leaves.term(Some(0));
    assert!(!before.is_over());
    let number = leaves.now();
    assert!(before.is_over());
    assert!(
        leaves.term(Some(0)).is_over(),
        "it only comes to its turn now"
    );
    let next = leaves.term(Some(number));
    assert!(!next.is_over() && !leaves.term(None).is_over());
    leaves.now();
    assert!(next.is_over());
}

/// A shell that sends its requests ahead has nothing else to do, also when it only changes the account.
/// The sign-in that waits for its server is left, and so is one that has not had its turn.
#[test]
fn a_request_for_another_account_ends_the_last_one_before_its_turn() {
    let mut client = Jellyfin::default();
    let places = client.places();
    let asks = |action: &str| {
        let mut request = json!({"action":action});
        if action != "logout" {
            request["server"] = "https://films.example".into();
        }
        match action {
            "login" => (request["username"], request["password"]) = ("Ada".into(), "a".into()),
            "restore" => request["credential"] = "a".into(),
            _ => {}
        }
        let reply = places.ahead(request.to_string().as_bytes()).unwrap();
        reply["ask"].as_u64().unwrap()
    };
    for (first, leaves) in [
        ("login", "logout"),
        ("login", "login"),
        ("connect", "login"),
        ("restore", "connect"),
        ("restore", "logout"),
    ] {
        let first = asks(first);
        let running = places.term(Some(first), None);
        assert!(!running.is_over());
        let second = asks(leaves);
        assert!(running.is_over(), "{leaves}");
        assert!(
            places.term(Some(first), None).is_over(),
            "its turn comes only now"
        );
        let next = asks("login");
        assert!(places.term(Some(second), None).is_over());
        assert!(!places.term(Some(next), None).is_over());
        // A request before it has its turn and leaves the account. The one that waits is known after that.
        request(&mut client, json!({"action":"logout","ask":second}));
        assert!(!places.term(Some(next), None).is_over());
        let last = asks("logout");
        assert!(places.term(Some(next), None).is_over());
        request(&mut client, json!({"action":"logout","ask":last}));
    }
}
