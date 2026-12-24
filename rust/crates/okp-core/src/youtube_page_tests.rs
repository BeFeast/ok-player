use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

const CHANNEL: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";

fn reply_with(id: &str) -> Value {
    json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {
        "richGridRenderer": {"contents": [{"richItemRenderer": {"content": {"videoRenderer": {
            "videoId": id,
            "title": {"simpleText": "Kernel scheduling"},
            "ownerText": {"runs": [{"text": "Dev Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": CHANNEL}}}]},
            "lengthText": {"simpleText": "12:30"}
        }}}}]}
    }}}]}}})
}

/// Serves replies one by one. Each waits for a permit and reports the request it got.
/// `set_cookie` in a reply is sent as a header too, and `status` as the status line.
fn server(replies: Vec<Value>) -> (String, Sender<()>, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (permit, wait) = channel();
    let (seen, requests) = channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut text = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                text.extend_from_slice(&chunk[..n]);
                let whole = String::from_utf8_lossy(&text).to_lowercase();
                if let Some((head, body)) = whole.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |n| n.trim().parse::<usize>().unwrap());
                    if n == 0 || body.len() >= length {
                        break;
                    }
                }
            }
            seen.send(String::from_utf8_lossy(&text).to_lowercase())
                .unwrap();
            wait.recv().unwrap();
            let body = reply.to_string();
            let cookie = reply["set_cookie"]
                .as_str()
                .map(|cookie| format!("Set-Cookie: {cookie}\r\n"))
                .unwrap_or_default();
            let status = reply["status"].as_str().unwrap_or("200 OK");
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{cookie}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (origin, permit, requests)
}

fn page(dir: &std::path::Path, private: bool, origin: &str) -> YoutubePage {
    let client = YoutubeBrowseClient::for_loopback_test(origin.to_owned(), unix_now() as u64);
    YoutubePage::with_client(dir, private, client)
}

fn ask(page: &YoutubePage, request: Value) -> Value {
    page.request(request.to_string().as_bytes())
}

fn view(page: &YoutubePage, feed: &str) -> Value {
    ask(
        page,
        json!({"op": "view", "feed": feed, "hour": 12, "limit": 50}),
    )
}

fn account() -> Value {
    let cookie = |name: &str| {
        json!({"name": name, "value": "fixture", "domain": ".youtube.com", "path": "/",
               "secure": true, "http_only": true, "expires": 4_102_444_800_i64})
    };
    json!([cookie("SAPISID"), cookie("LOGIN_INFO")])
}

#[test]
fn a_signed_in_page_lists_subscriptions_and_keeps_the_users_marks() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, requests) = server(vec![reply_with("vidLegacy01")]);
    let page = page(dir.path(), false, &origin);
    permit.send(()).unwrap();
    let reply = ask(
        &page,
        json!({"op": "fetch", "feed": "for_me", "session": 0, "cookies": account()}),
    );
    assert_eq!(reply["error"], Value::Null);
    assert_eq!(reply["signed"], true);
    assert!(requests.recv().unwrap().contains("\r\ncookie:"));

    let shown = view(&page, "subscriptions");
    assert_eq!(shown["items"][0]["id"], "vidLegacy01");
    assert_eq!(shown["items"][0]["channel"], "Dev Channel");
    assert_eq!(shown["items"][0]["duration"], 750);
    assert_eq!(shown["subscriptions_fresh"], true);

    let mark = |action: &str| {
        ask(
            &page,
            json!({"op": "triage", "action": action, "video_id": "vidLegacy01"}),
        )
    };
    assert_eq!(mark("later")["toast"], "Added to Watch Later");
    assert_eq!(
        view(&page, "watch_later")["items"][0]["later"],
        Value::Bool(true)
    );
    assert_eq!(mark("viewed")["toast"], "Marked viewed");
    assert_eq!(view(&page, "subscriptions")["total"], 0);
    assert_eq!(ask(&page, json!({"op": "undo"}))["toast"], "Undone");
    assert_eq!(view(&page, "subscriptions")["total"], 1);

    let again = YoutubePage::new(dir.path(), false);
    assert_eq!(view(&again, "watch_later")["total"], 1);
    assert_eq!(view(&again, "subscriptions")["total"], 1);
    let saved = std::fs::read_to_string(dir.path().join("youtube-feed-cache.json")).unwrap();
    assert!(!saved.contains("fixture"));
}

#[test]
fn a_search_never_sends_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, requests) = server(vec![reply_with("vidSearch01")]);
    let page = page(dir.path(), false, &origin);
    permit.send(()).unwrap();
    let reply = ask(
        &page,
        json!({"op": "fetch", "feed": "search:Kernel", "session": 0, "cookies": account()}),
    );
    assert_eq!(reply["signed"], false);
    let sent = requests.recv().unwrap();
    assert!(!sent.contains("\r\ncookie:") && !sent.contains("\r\nauthorization:"));
    assert_eq!(
        view(&page, "search:Kernel")["items"][0]["id"],
        "vidSearch01"
    );
}

#[test]
fn a_private_session_reads_no_account_feed_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let page = page(dir.path(), true, "http://127.0.0.1:9");
    let reply = ask(
        &page,
        json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
    );
    assert_eq!(reply["error"], BrowseError::PrivateSession.user_message());
    ask(
        &page,
        json!({"op": "progress", "url": "https://www.youtube.com/watch?v=vidLegacy01",
               "position": 50.0, "duration": 100.0, "finished": false}),
    );
    ask(
        &page,
        json!({"op": "prefs", "prefs": {"hide_shorts": false}}),
    );
    assert_eq!(view(&page, "for_me")["prefs"]["hide_shorts"], false);
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn a_reply_that_arrives_after_going_private_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, requests) = server(vec![reply_with("vidLegacy01")]);
    let page = Arc::new(page(dir.path(), false, &origin));
    let reader = page.clone();
    let read = std::thread::spawn(move || {
        ask(
            &reader,
            json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
        )
    });
    requests.recv().unwrap();
    // The request is on its way and the page still answers.
    ask(
        &page,
        json!({"op": "session", "private": true, "session": 1}),
    );
    permit.send(()).unwrap();
    assert_eq!(read.join().unwrap(), json!({}));
    assert_eq!(view(&page, "subscriptions")["total"], 0);
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn cookies_rotated_by_a_dropped_reply_are_handed_back_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let mut reply = reply_with("vidLegacy01");
    reply["set_cookie"] = "SIDCC=rotated-fixture; Domain=.youtube.com; Path=/; Secure".into();
    let (origin, permit, requests) = server(vec![reply]);
    let page = Arc::new(page(dir.path(), false, &origin));
    let reader = page.clone();
    let read = std::thread::spawn(move || {
        ask(
            &reader,
            json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
        )
    });
    requests.recv().unwrap();
    ask(&page, json!({"op": "forget", "session": 1}));
    permit.send(()).unwrap();
    let reply = read.join().unwrap();
    assert_eq!(reply.as_object().unwrap().len(), 1);
    assert_eq!(reply["rotated"][0]["name"], "SIDCC");
    assert_eq!(reply["rotated"][0]["value"], "rotated-fixture");
    for page in [&*page, &YoutubePage::new(dir.path(), false)] {
        assert_eq!(view(page, "subscriptions")["total"], 0);
    }
}

#[test]
fn cookies_rotated_by_a_refusal_are_handed_back() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, _requests) = server(vec![json!({
        "status": "429 Too Many Requests",
        "set_cookie": "SIDCC=rotated-fixture; Domain=.youtube.com; Path=/; Secure",
    })]);
    let page = page(dir.path(), false, &origin);
    permit.send(()).unwrap();
    let reply = ask(
        &page,
        json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
    );
    assert_eq!(reply["error"], BrowseError::RateLimited.user_message());
    assert_eq!(reply["signed_out"], false);
    assert_eq!(reply["rotated"].as_array().unwrap().len(), 1);
    assert_eq!(reply["rotated"][0]["value"], "rotated-fixture");
}

#[test]
fn watching_to_the_end_takes_the_video_off_the_unwatched_list() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, _requests) = server(vec![reply_with("vidLegacy01")]);
    let page = page(dir.path(), false, &origin);
    permit.send(()).unwrap();
    ask(
        &page,
        json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
    );
    let reply = ask(
        &page,
        json!({"op": "progress", "url": "https://www.youtube.com/watch?v=vidLegacy01",
               "position": 750.0, "duration": 750.0, "finished": true}),
    );
    assert_eq!(reply["changed"], true);
    assert_eq!(view(&page, "subscriptions")["total"], 0);
}

#[test]
fn a_request_queued_before_the_session_changed_never_starts() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing listens: a request that started would answer with an error.
    let page = page(dir.path(), true, "http://127.0.0.1:9");
    ask(
        &page,
        json!({"op": "session", "private": false, "session": 1}),
    );
    let late = json!({"op": "fetch", "feed": "search:secret", "session": 0});
    assert_eq!(ask(&page, late), json!({}));
}

#[test]
fn another_account_never_sees_the_feed_of_the_one_before() {
    let dir = tempfile::tempdir().unwrap();
    let (origin, permit, _requests) = server(vec![reply_with("vidLegacy01")]);
    let page = page(dir.path(), false, &origin);
    permit.send(()).unwrap();
    ask(
        &page,
        json!({"op": "fetch", "feed": "subscriptions", "session": 0, "cookies": account()}),
    );
    assert_eq!(view(&page, "subscriptions")["total"], 1);
    ask(&page, json!({"op": "forget", "session": 1}));
    for page in [&page, &YoutubePage::new(dir.path(), false)] {
        let shown = view(page, "subscriptions");
        assert_eq!(shown["total"], 0);
        assert_eq!(shown["subscriptions_fresh"], false);
    }
}

#[test]
fn a_state_file_changed_elsewhere_is_merged_and_an_unreadable_one_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let topic = |page: &YoutubePage, query: &str| ask(page, json!({"op": "topic", "query": query}));
    let first = YoutubePage::new(dir.path(), false);
    let second = YoutubePage::new(dir.path(), false);
    assert_eq!(topic(&first, "jazz"), json!({}));
    assert_eq!(topic(&second, "rust kernel"), json!({}));
    let again = YoutubePage::new(dir.path(), false);
    for query in ["search:jazz", "search:rust kernel"] {
        assert_eq!(view(&again, query)["saved_topic"], true);
    }
    let file = dir.path().join("youtube-manager.json");
    std::fs::write(&file, "{\"version\": 99}").unwrap();
    assert_eq!(topic(&again, "piano")["error"], NOT_SAVED);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"version\": 99}");
    assert_eq!(view(&again, "for_me")["damaged"], true);
}
