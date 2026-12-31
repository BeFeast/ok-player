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
    silent_and(replies, path, nth, |_| ())
}

/// The same, and `hears` is told of each request before its answer.
fn silent_and(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
    path: &'static str,
    nth: usize,
    mut hears: impl FnMut(&Request) + Send + 'static,
) -> Silent {
    let (tell, asked) = channel();
    let (go, wait) = channel();
    let mut seen = 0;
    let (url, calls) = serve_with_hook(replies, move |request| {
        hears(request);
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

/// The decoder asks for it.
fn opens(stream: &Value) -> bool {
    DirectStream::open(stream.as_str().unwrap()).is_some()
}

fn is_kept(dir: &tempfile::TempDir, place: &str) -> bool {
    let files = std::fs::read_dir(dir.path()).unwrap();
    let mut texts = files.filter_map(|file| std::fs::read_to_string(file.unwrap().path()).ok());
    texts.any(|text| text.contains(place))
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
        let block = "Content-Range: bytes 0-1048575/2097155\r\nETag: \"one\"\r\n";
        replies.push((206, vec![7; 1_048_576], block));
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
        let mut film = DirectStream::open(stream.as_str().unwrap()).unwrap();
        assert_eq!(film.read_chunk(2).unwrap(), [7, 7]);
        // Let the single-threaded server finish writing the block before it accepts history.
        let mut offset = 2;
        while offset < 1_048_576 {
            let chunk = film.read_chunk(1_048_576 - offset).unwrap();
            assert!(!chunk.is_empty());
            offset += chunk.len();
        }
        let reads = begins(&client, json!({"action":"history"}));
        server.asked.recv_timeout(SERVER_WAIT).unwrap();
        if leaves {
            sign_out.now();
        }
        // What has been read already is not given either.
        assert!(film.seek_to(0));
        assert_eq!(
            film.read_chunk(1).is_ok(),
            !leaves,
            "the server still says nothing"
        );
        let pin = direct::resume_pin(stream.as_str().unwrap());
        assert_eq!(pin.is_some(), !leaves);
        server.go.send(()).unwrap();
        reads.join().unwrap();
        let client = &mut client.lock().unwrap();
        request(client, observe(&stream, 3190.0, false));
        assert!(!is_kept(&dir, "3200"));
        said.push(request(client, observe(&stream, 3200.0, true)));
        assert!(is_kept(&dir, "3200"), "{leaves}");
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
    for goes_ahead in [false, true] {
        changes_the_account(goes_ahead);
    }
}

fn changes_the_account(goes_ahead: bool) {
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
    let places = client.lock().unwrap().places();
    let numbered = |mut request: Value| {
        let reply = places.ahead(request.to_string().as_bytes()).unwrap();
        request["ask"] = reply["ask"].clone();
        request
    };
    let first = if goes_ahead {
        numbered(sign_in.clone())
    } else {
        sign_in.clone()
    };
    let first = begins(&client, first);
    server.asked.recv_timeout(SERVER_WAIT).unwrap();
    let next = if goes_ahead {
        numbered(sign_in)
    } else {
        let mut next = sign_in;
        next["after"] = sign_out.now().into();
        next
    };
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
    request(client, next);
    let reply = play(client);
    assert!(opens(&reply["stream"]), "{reply}");
    assert_eq!(logouts(&server.calls.join().unwrap()), 1);
}

/// The same when the sign-in had no turn until after the sign-out: with a password, with a code from
/// another device, and with a saved credential.
#[test]
fn a_sign_in_that_has_its_turn_after_the_sign_out_opens_nothing() {
    for way in ["login", "connect", "restore"] {
        let dir = tempfile::tempdir().unwrap();
        let json = |value: Value| (200, value.to_string().into_bytes(), "");
        let me = json(json!({"Id":Uuid::from_u128(1),"Name":"Viewer"}));
        let mut replies = match way {
            "connect" => vec![
                json(json!({"Secret":"hidden","Code":"012345"})),
                json(json!({"Authenticated":true})),
                (200, account(1), ""),
                me,
            ],
            "restore" => vec![
                (200, account(1), ""),
                json(json!({"Id":Uuid::from_u128(801)})),
                me,
            ],
            _ => vec![(200, account(1), "")],
        };
        // The file is not asked for.
        replies.extend([(200, page(), ""), film()[0].clone(), (204, vec![], "")]);
        let (url, calls) = serve_with_headers(replies);
        let mut client = Jellyfin::default();
        let mut sign_in = match way {
            "connect" => json!({"action":"connect","server":url}),
            _ => json!({"action":"login","server":url,"username":"Ada","password":"a secret"}),
        };
        if way == "restore" {
            assert!(request(&mut client, sign_in)["user"].is_string());
            request(&mut client, scope(&dir, false));
            let kept = request(&mut client, json!({"action":"credential"}));
            assert!(kept["credential"].is_string(), "{kept}");
            sign_in = json!({"action":"restore","server":kept["server"],
                "credential":kept["credential"]});
            request(&mut client, json!({"action":"disconnect"}));
        }
        sign_in["after"] = 0.into();
        client.sign_out().now();
        let mut reply = request(&mut client, sign_in);
        if way == "connect" {
            assert_eq!(reply["code"], "012345", "{reply}");
            reply = request(&mut client, json!({"action":"poll"}));
        }
        assert!(reply["user"].is_string(), "{way}: {reply}");
        request(&mut client, scope(&dir, false));
        request(&mut client, json!({"action":"history"}));
        let reply = request(&mut client, json!({"action":"play","id":ID}));
        let stream = &reply["stream"];
        assert!(stream.is_null() || !opens(stream), "{way}: {reply}");
        request(&mut client, json!({"action":"logout"}));
        assert_eq!(logouts(&calls.join().unwrap()), 1, "{way}");
    }
}

/// A new content policy came over the film that plays, and nobody knows yet whether it allows the film.
/// That is still asked after the sign-out: otherwise the last place would be lost.
#[test]
fn the_last_place_is_saved_when_the_policy_has_to_look_at_the_film_first() {
    let dir = tempfile::tempdir().unwrap();
    let library = json!({"Id":Uuid::from_u128(0xa1),"Name":"Films","Type":"CollectionFolder",
        "CollectionType":"movies"});
    let views = json!({"Items":[library]}).to_string().into_bytes();
    let above = json!([library]).to_string().into_bytes();
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.extend(film());
    replies.extend([(200, views, ""), (200, page(), ""), (200, above, "")]);
    replies.push((204, vec![], ""));
    let (url, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let stream = &play["stream"];
    request(&mut client, observe(stream, 3190.0, false));
    // Another library is hidden from now on.
    let mut narrower = scope(&dir, false);
    narrower["show_adult"] = false.into();
    narrower["private_libraries"] = json!([Uuid::from_u128(0xa2)]);
    let reply = request(&mut client, narrower);
    assert!(reply["error"].is_null(), "{reply}");
    client.sign_out().now();
    let said = request(&mut client, observe(stream, 3200.0, true));
    assert_eq!(said, json!({"saved":true}));
    assert!(is_kept(&dir, "3200"));
    request(&mut client, json!({"action":"logout"}));
    let calls = calls.join().unwrap();
    assert!(calls[6].line.contains("/Ancestors"), "{}", calls[6].line);
    assert_eq!(logouts(&calls), 1);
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

/// A row of Up Next that the decoder asks for after the sign-out opens nothing, and is still the row whose
/// place is to be saved.
#[test]
fn a_row_that_does_not_open_after_the_sign_out_keeps_what_its_place_needs() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = sources["MediaSources"].clone();
    let listed = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.extend(film());
    replies.extend([(200, listed, ""), (204, vec![], "")]);
    let (url, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let pin = direct::resume_pin(play["stream"].as_str().unwrap()).unwrap();
    let film = crate::queue_resume::JellyfinRef {
        profile: pin.0,
        item: pin.1,
        edition: pin.2,
    };
    let rows = client
        .authorize_resume_pins(std::slice::from_ref(&film))
        .unwrap();
    let Session::Ready(server) = &client.session else {
        panic!("signed out");
    };
    let server = Arc::clone(server);
    assert!(direct::saved::can_follow(&server, &rows[0]));
    client.sign_out().now();
    // Nor does what Play has given out and nobody has opened yet.
    assert!(!opens(&play["stream"]));
    assert!(DirectStream::open(&rows[0]).is_none());
    assert!(direct::resume_pin(&rows[0]).is_none());
    assert!(direct::saved::can_follow(&server, &rows[0]));
    request(&mut client, json!({"action":"logout"}));
    assert!(!direct::saved::can_follow(&server, &rows[0]));
    assert_eq!(logouts(&calls.join().unwrap()), 1);
}

/// A phone browses with the same client. It is told of the sign-out, and does not end the account for the
/// `logout` that is still to come. Nor is the server asked for it any more.
#[test]
fn a_phone_sees_nothing_after_the_sign_out() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve(vec![(200, account(1)), (204, vec![])]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    assert!(client.remote_libraries().is_ok());
    let found = client.remote_search_shows("Sea").ok().unwrap();
    assert!(found.may_be_shown());
    client.sign_out().now();
    assert!(!found.may_be_shown(), "nor what was found before");
    assert!(client.remote_libraries().is_err());
    assert!(client.remote_search("Sea").is_err());
    request(&mut client, json!({"action":"logout"}));
    assert_eq!(logouts(&calls.join().unwrap()), 1);
}

/// The server answers a phone when the viewer has just signed out.
#[test]
fn a_phone_does_not_get_an_answer_that_comes_after_the_sign_out() {
    for leaves in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let left = Arc::new(Mutex::new(None::<SignOut>));
        let leave = Arc::clone(&left);
        let replies = vec![(200, account(1), ""), (200, page(), ""), (204, vec![], "")];
        let (url, calls) = serve_with_hook(replies, move |request| {
            if request.line.contains("searchTerm=")
                && let Some(leave) = leave.lock().unwrap().take()
            {
                leave.now();
            }
        });
        let mut client = Jellyfin::default();
        login(&mut client, &url);
        request(&mut client, scope(&dir, false));
        if leaves {
            *left.lock().unwrap() = Some(client.sign_out());
        }
        assert_eq!(client.remote_search("Sea").is_ok(), !leaves);
        request(&mut client, json!({"action":"logout"}));
        assert_eq!(logouts(&calls.join().unwrap()), 1);
    }
}

/// The Mac leaves the account when a private session begins and when it ends, and takes the saved sign-in
/// up again. The rows of Up Next open then, and a phone sees the library, also after two in a row and
/// after a server that was away at the first try.
#[test]
fn a_saved_sign_in_that_is_taken_up_again_is_a_new_one() {
    for goes_ahead in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut row = movie();
        let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
        row["MediaSources"] = sources["MediaSources"].clone();
        let listed = (
            200,
            serde_json::to_vec(&json!({"Items":[row]})).unwrap(),
            "",
        );
        let public = json!({"Id":Uuid::from_u128(801)}).to_string().into_bytes();
        let me = json!({"Id":Uuid::from_u128(1),"Name":"Viewer"})
            .to_string()
            .into_bytes();
        let mut replies = vec![(200, account(1), ""), (200, page(), "")];
        replies.extend(film());
        replies.push(listed.clone());
        // How often the viewer leaves, and whether the server is away at the first try.
        let turns = [(1, false), (2, false), (1, true)];
        for (_, away) in turns {
            if away {
                replies.push((503, vec![], ""));
            }
            replies.extend([
                (200, public.clone(), ""),
                (200, me.clone(), ""),
                listed.clone(),
            ]);
        }
        replies.extend(film());
        replies.push((204, vec![], ""));
        let (url, calls) = serve_with_headers(replies);
        let mut client = Jellyfin::default();
        let (places, sign_out) = (client.places(), client.sign_out());
        let mut last = 0;
        let mut asks = |mut request: Value| {
            if goes_ahead {
                if let Some(reply) = places.ahead(request.to_string().as_bytes()) {
                    request["ask"] = reply["ask"].clone();
                }
            } else if request["action"] == "disconnect" {
                last = sign_out.now();
            } else {
                request["after"] = last.into();
            }
            request
        };
        login(&mut client, &url);
        request(&mut client, scope(&dir, false));
        request(&mut client, json!({"action":"history"}));
        let play = request(&mut client, json!({"action":"play","id":ID}));
        let pin = direct::resume_pin(play["stream"].as_str().unwrap()).unwrap();
        let film = [crate::queue_resume::JellyfinRef {
            profile: pin.0,
            item: pin.1,
            edition: pin.2,
        }];
        let saved = request(&mut client, json!({"action":"credential"}));
        let restore =
            json!({"action":"restore","server":saved["server"],"credential":saved["credential"]});
        let mut rows = client.authorize_resume_pins(&film).unwrap();
        for (leaves, away) in turns {
            let said = format!("ahead: {goes_ahead}, {leaves} {away}");
            assert!(direct::resume_pin(&rows[0]).is_some(), "{said}");
            for _ in 0..leaves {
                let disconnect = asks(json!({"action":"disconnect"}));
                assert!(direct::resume_pin(&rows[0]).is_none(), "{said}");
                assert_eq!(request(&mut client, disconnect), json!({}), "{said}");
            }
            if away {
                let reply = request(&mut client, asks(restore.clone()));
                assert!(reply["error"].is_string(), "{said}");
            }
            let reply = request(&mut client, asks(restore.clone()));
            assert_eq!(reply["user"], "Viewer", "{said}: {reply}");
            request(&mut client, scope(&dir, false));
            assert!(client.remote_libraries().is_ok(), "{said}");
            rows = client.authorize_resume_pins(&film).unwrap();
        }
        assert!(DirectStream::open(&rows[0]).is_some());
        request(&mut client, json!({"action":"logout"}));
        assert_eq!(logouts(&calls.join().unwrap()), 1);
    }
}

/// The same for a film that was opened a second time from the address that Play had given it.
#[test]
fn a_film_that_was_opened_again_keeps_what_its_place_needs() {
    let _only = crate::jellyfin::tests::again::only_player();
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = sources["MediaSources"].clone();
    let listed = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.extend(film());
    replies.push((200, listed, ""));
    replies.extend(film());
    replies.push((204, vec![], ""));
    let (url, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let stream = play["stream"].as_str().unwrap();
    drop(DirectStream::open(stream).unwrap());
    drop(DirectStream::open(stream).unwrap());
    let Session::Ready(server) = &client.session else {
        panic!("signed out");
    };
    let server = Arc::clone(server);
    assert!(direct::again::can_follow(&server, stream));
    client.sign_out().now();
    assert!(DirectStream::open(stream).is_none());
    assert!(direct::again::can_follow(&server, stream));
    request(&mut client, json!({"action":"logout"}));
    assert!(!direct::again::can_follow(&server, stream));
    assert_eq!(logouts(&calls.join().unwrap()), 1);
}

/// A row that a Retry has opened is proved anew at each opening. The viewer signs out while the server is
/// silent to that question: the row opens nothing, and its last place is saved. Not when the server then
/// says that the account does not get the film any more.
#[test]
fn a_row_that_is_asked_for_again_during_the_sign_out_keeps_its_last_place() {
    for refusal in [Refusal::None, Refusal::First, Refusal::DuringTheReport] {
        signs_out_while_a_row_is_asked_for_again(refusal);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Refusal {
    None,
    /// Before the player says where the film is.
    First,
    /// While that report waits for the files of the film.
    DuringTheReport,
}

fn signs_out_while_a_row_is_asked_for_again(refusal: Refusal) {
    let refused = refusal == Refusal::First;
    let saves = refusal == Refusal::None;
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = sources["MediaSources"].clone();
    let listed = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let listed = (200, listed, "");
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.extend(film());
    replies.extend([listed.clone(), (200, original(&["other"]), "")]);
    replies.push(listed.clone());
    replies.extend(film());
    // The third opening, and then what the first report of the place asks.
    if refused {
        replies.push((200, br#"{"Items":[]}"#.to_vec(), ""));
    } else {
        replies.extend([listed, (200, original(&["edit"]), "")]);
    }
    replies.push((204, vec![], ""));
    let refuses = Arc::new(Mutex::new(None::<String>));
    let next = Arc::clone(&refuses);
    let server = silent_and(replies, "/Items?", 4, move |request| {
        if request.line.contains("/PlaybackInfo")
            && let Some(row) = next.lock().unwrap().take()
        {
            direct::saved::refuse(&row);
        }
    });
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let pin = direct::resume_pin(play["stream"].as_str().unwrap()).unwrap();
    let film = crate::queue_resume::JellyfinRef {
        profile: pin.0,
        item: pin.1,
        edition: pin.2,
    };
    let rows = client
        .authorize_resume_pins(std::slice::from_ref(&film))
        .unwrap();
    let row = json!(rows[0]);
    assert!(!opens(&row), "its edition is gone");
    assert!(opens(&row), "Retry");
    let again = {
        let row = row.clone();
        thread::spawn(move || opens(&row))
    };
    server.asked.recv_timeout(SERVER_WAIT).unwrap();
    let Session::Ready(account) = &client.session else {
        panic!("signed out");
    };
    let account = Arc::clone(account);
    assert!(!direct::saved::can_follow(&account, &rows[0]));
    client.sign_out().now();
    assert!(direct::saved::can_follow(&account, &rows[0]));
    server.go.send(()).unwrap();
    assert!(!again.join().unwrap());
    assert_eq!(direct::saved::can_follow(&account, &rows[0]), !refused);
    if refusal == Refusal::DuringTheReport {
        *refuses.lock().unwrap() = Some(rows[0].clone());
    }
    request(&mut client, observe(&row, 3190.0, false));
    let said = request(&mut client, observe(&row, 3200.0, true));
    assert_eq!(said == json!({"saved":true}), saves, "{said}");
    assert_eq!(is_kept(&dir, "3200"), saves);
    request(&mut client, json!({"action":"logout"}));
    assert!(!direct::saved::can_follow(&account, &rows[0]));
    assert_eq!(logouts(&server.calls.join().unwrap()), 1);
}

/// The same for a row that is opened for the first time: only the files of the film are asked for then.
#[test]
fn a_row_that_the_server_refuses_during_the_sign_out_keeps_no_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = sources["MediaSources"].clone();
    let listed = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let mut replies = vec![(200, account(1), ""), (200, page(), "")];
    replies.extend(film());
    replies.extend([(200, listed, ""), (404, vec![], ""), (204, vec![], "")]);
    let server = silent(replies, "/PlaybackInfo", 2);
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let pin = direct::resume_pin(play["stream"].as_str().unwrap()).unwrap();
    let film = crate::queue_resume::JellyfinRef {
        profile: pin.0,
        item: pin.1,
        edition: pin.2,
    };
    let rows = client
        .authorize_resume_pins(std::slice::from_ref(&film))
        .unwrap();
    let row = json!(rows[0]);
    let first = {
        let row = row.clone();
        thread::spawn(move || opens(&row))
    };
    server.asked.recv_timeout(SERVER_WAIT).unwrap();
    let Session::Ready(account) = &client.session else {
        panic!("signed out");
    };
    let account = Arc::clone(account);
    client.sign_out().now();
    assert!(direct::saved::can_follow(&account, &rows[0]));
    server.go.send(()).unwrap();
    assert!(!first.join().unwrap());
    assert!(!direct::saved::can_follow(&account, &rows[0]));
    request(&mut client, observe(&row, 3190.0, false));
    request(&mut client, observe(&row, 3200.0, true));
    assert!(!is_kept(&dir, "3200"));
    request(&mut client, json!({"action":"logout"}));
    assert_eq!(logouts(&server.calls.join().unwrap()), 1);
}

#[derive(Clone, Copy)]
enum SignOutFolderOutcome {
    UnavailableStatus,
    UnavailableMalformed,
    HiddenFolder,
}

/// Signing out while a saved row's parent folders are being checked keeps the exit position when
/// the folder check ends in `FoldersUnavailable`, and drops it when the folder turns out hidden.
#[test]
fn sign_out_during_folder_check_preserves_place_on_unavailable_and_drops_it_when_hidden() {
    for outcome in [
        SignOutFolderOutcome::UnavailableStatus,
        SignOutFolderOutcome::UnavailableMalformed,
        SignOutFolderOutcome::HiddenFolder,
    ] {
        let saves = !matches!(outcome, SignOutFolderOutcome::HiddenFolder);
        let dir = tempfile::tempdir().unwrap();
        let root = Uuid::from_u128(0xa1);
        let parent_folder = Uuid::from_u128(0xb1);
        let views = serde_json::to_vec(&json!({
            "Items": [{
                "Id": root.simple().to_string(),
                "Name": "Films",
                "Type": "CollectionFolder",
                "CollectionType": "movies",
            }]
        }))
        .unwrap();

        let mut row = movie();
        let sources: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
        row["MediaSources"] = sources["MediaSources"].clone();
        row["ParentId"] = parent_folder.simple().to_string().into();
        let page_bytes = serde_json::to_vec(&json!({"Items": [row.clone()]})).unwrap();
        let listed = (
            200,
            serde_json::to_vec(&json!({"Items": [row]})).unwrap(),
            "",
        );

        let folder_reply = match outcome {
            SignOutFolderOutcome::UnavailableStatus => (500, Vec::new(), ""),
            SignOutFolderOutcome::UnavailableMalformed => (200, b"[]".to_vec(), ""),
            SignOutFolderOutcome::HiddenFolder => (
                200,
                serde_json::to_vec(&json!([
                    {
                        "Id": parent_folder.simple().to_string(),
                        "ParentId": root.simple().to_string(),
                        "Name": "Trips",
                        "Type": "Folder",
                        "IsFolder": true,
                        "Tags": ["Adult"],
                    },
                    {
                        "Id": root.simple().to_string(),
                        "Name": "Films",
                        "Type": "CollectionFolder",
                        "CollectionType": "movies",
                    }
                ]))
                .unwrap(),
                "",
            ),
        };

        let mut replies = vec![
            (200, account(1), ""),
            (200, views, ""),
            (200, page_bytes, ""),
        ];
        replies.extend(film());
        replies.extend([listed.clone(), (200, original(&["other"]), "")]);
        replies.push(listed.clone());
        replies.extend(film());
        replies.extend([listed, folder_reply]);
        if saves {
            replies.push((200, original(&["edit"]), ""));
        }
        replies.push((204, Vec::new(), ""));

        let server = silent(replies, "/Ancestors", 1);
        let mut client = Jellyfin::default();
        login(&mut client, &server.url);
        let mut visible = scope(&dir, false);
        visible["show_adult"] = false.into();
        visible["libraries"] = true.into();
        request(&mut client, visible);
        request(&mut client, json!({"action": "history"}));
        let play = request(&mut client, json!({"action": "play", "id": ID}));
        let pin = direct::resume_pin(play["stream"].as_str().unwrap()).unwrap();
        let film_ref = crate::queue_resume::JellyfinRef {
            profile: pin.0,
            item: pin.1,
            edition: pin.2,
        };
        let rows = client
            .authorize_resume_pins(std::slice::from_ref(&film_ref))
            .unwrap();
        let row_stream = json!(rows[0]);
        assert!(!opens(&row_stream), "edition temporarily gone");
        assert!(opens(&row_stream), "Retry restores row");

        let again = {
            let row_stream = row_stream.clone();
            thread::spawn(move || opens(&row_stream))
        };
        server.asked.recv_timeout(SERVER_WAIT).unwrap();
        let Session::Ready(account) = &client.session else {
            panic!("signed out");
        };
        let account = Arc::clone(account);
        client.sign_out().now();
        assert!(direct::saved::can_follow(&account, &rows[0]));
        server.go.send(()).unwrap();
        assert!(!again.join().unwrap());
        assert_eq!(direct::saved::can_follow(&account, &rows[0]), saves);

        request(&mut client, observe(&row_stream, 3190.0, false));
        let said = request(&mut client, observe(&row_stream, 3200.0, true));
        assert_eq!(said == json!({"saved": true}), saves, "{said}");
        assert_eq!(is_kept(&dir, "3200"), saves);
        request(&mut client, json!({"action": "logout"}));
        assert!(!direct::saved::can_follow(&account, &rows[0]));
        assert_eq!(logouts(&server.calls.join().unwrap()), 1);
    }
}

/// Server A of a sign-in that was kept, and the request that takes it up again. It is silent then.
fn kept_on(dir: &tempfile::TempDir, client: &mut Jellyfin) -> (Silent, Value) {
    let json = |value: Value| (200, value.to_string().into_bytes(), "");
    let server = silent(
        vec![
            (200, account(1), ""),
            json(json!({"Id":Uuid::from_u128(801)})),
            json(json!({"Id":Uuid::from_u128(1),"Name":"Viewer"})),
        ],
        "/System/Info/Public",
        1,
    );
    login(client, &server.url);
    request(client, scope(dir, false));
    let kept = request(client, json!({"action":"credential"}));
    assert!(kept["credential"].is_string(), "{kept}");
    request(client, json!({"action":"disconnect"}));
    let restore = json!({"action":"restore","server":kept["server"],
        "credential":kept["credential"]});
    (server, restore)
}

/// Whether it ends within a second. The server waits for much longer.
fn ends_soon(work: &thread::JoinHandle<Value>) -> bool {
    let began = Instant::now();
    while !work.is_finished() && began.elapsed() < Duration::from_secs(1) {
        thread::sleep(Duration::from_millis(5));
    }
    work.is_finished()
}

/// The viewer signs in somewhere else while the last server says nothing (#1913). A shell that does not
/// ask for it waits as before.
#[test]
fn a_restore_that_gives_way_does_not_hold_up_the_sign_in_on_another_server() {
    for gives_way in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(Mutex::new(Jellyfin::default()));
        let sign_out = client.lock().unwrap().sign_out();
        let (silent, mut restore) = kept_on(&dir, &mut client.lock().unwrap());
        restore["after"] = 0.into();
        if gives_way {
            restore["gives_way"] = true.into();
        }
        let restores = begins(&client, restore);
        silent.asked.recv_timeout(SERVER_WAIT).unwrap();
        let number = sign_out.now();
        assert_eq!(ends_soon(&restores), gives_way);
        if !gives_way {
            silent.go.send(()).unwrap();
            assert!(restores.join().unwrap()["user"].is_string());
            silent.calls.join().unwrap();
            continue;
        }
        let reply = restores.join().unwrap();
        assert!(reply["error"].is_string(), "{reply}");
        assert!(
            reply["user"].is_null() && reply["expired"] != true,
            "{reply}"
        );
        assert!(reply["serverChanged"].is_null(), "{reply}");

        let (other, calls) = serve_with_headers(vec![(200, account(1), "")]);
        let signs_in = begins(
            &client,
            json!({"action":"login","server":other,"username":"Ada","password":"a secret",
                "after":number}),
        );
        assert!(ends_soon(&signs_in));
        assert!(signs_in.join().unwrap()["user"].is_string());
        // The silent one speaks at last.
        silent.go.send(()).unwrap();
        assert_eq!(logouts(&silent.calls.join().unwrap()), 0);
        let client = &mut client.lock().unwrap();
        request(client, scope(&dir, false));
        let kept = request(client, json!({"action":"credential"}));
        assert!(
            other.starts_with(kept["server"].as_str().unwrap()),
            "{kept}"
        );
        assert_eq!(logouts(&calls.join().unwrap()), 0);
    }
}

/// The answer comes in the moment in which the viewer leaves. Either way the grant on the server stays,
/// and the next account is the one that was asked for.
#[test]
fn an_answer_in_the_moment_of_leaving_lets_nobody_in_and_revokes_nothing() {
    for round in 0..12_u64 {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(Mutex::new(Jellyfin::default()));
        let sign_out = client.lock().unwrap().sign_out();
        let (silent, mut restore) = kept_on(&dir, &mut client.lock().unwrap());
        restore["after"] = 0.into();
        restore["gives_way"] = true.into();
        let restores = begins(&client, restore);
        silent.asked.recv_timeout(SERVER_WAIT).unwrap();
        silent.go.send(()).unwrap();
        thread::sleep(Duration::from_millis(round));
        sign_out.now();
        assert!(ends_soon(&restores));
        let reply = restores.join().unwrap();
        assert!(reply["expired"] != true, "{round}: {reply}");
        assert!(reply["serverChanged"].is_null(), "{round}: {reply}");
        // As the shell leaves it: the client goes, the grant stays.
        let (other, calls) = serve_with_headers(vec![(200, account(1), "")]);
        let client = &mut client.lock().unwrap();
        request(client, json!({"action":"disconnect"}));
        let reply = login(client, &other);
        request(client, scope(&dir, false));
        let kept = request(client, json!({"action":"credential"}));
        assert!(
            other.starts_with(kept["server"].as_str().unwrap()),
            "{round}: {kept} {reply:?}"
        );
        assert_eq!(logouts(&silent.calls.join().unwrap()), 0, "{round}");
        calls.join().unwrap();
    }
}

/// It had no turn before the viewer left: no server is asked.
#[test]
fn a_restore_that_gives_way_and_comes_late_asks_nobody() {
    let sign_out = SignOut::default();
    let term = sign_out.term(Some(0));
    assert_eq!(term.unless_left(|| 1), Some(1));
    sign_out.now();
    let (tell, asked) = channel();
    let left = term.unless_left(move || tell.send(()));
    assert!(left.is_none());
    // The other end is gone without a word when the work was never begun.
    assert!(asked.recv_timeout(SERVER_WAIT).is_err());
}
