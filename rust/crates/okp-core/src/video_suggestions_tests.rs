use super::*;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Instant;

const ONE: &str = "sample12345";
const TWO: &str = "example1234";

/// A service that gives each request the next of `replies` after `wait`, and what it was asked.
fn service(wait: Duration, replies: Vec<String>) -> (Service, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (asked, requests) = channel();
    thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(it) = line.to_lowercase().strip_prefix("content-length:") {
                    length = it.trim().parse().unwrap();
                }
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let _ = asked.send(head + &String::from_utf8(body).unwrap());
            thread::sleep(wait);
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let service = Service {
        address,
        key: "the key".into(),
        on: true,
    };
    (service, requests)
}

fn http(status: &str, kind: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
fn ok(body: &Value) -> String {
    http("200 OK", "application/json", &body.to_string())
}
fn item(id: &str) -> Value {
    json!({"id": id, "score": 70, "reason": "Practice one step"})
}
fn ids(suggestions: &[Suggestion]) -> Vec<&str> {
    suggestions.iter().map(|it| it.id.as_str()).collect()
}

#[test]
fn suggestions_come_in_the_order_of_the_service_with_what_it_says_of_them() {
    let full = json!({"id": TWO, "score": 80, "title": "A title", "author": "Somebody",
        "reason": "Next exercise", "goal": "Edit a live take", "step": 2, "learn": "Align two angles",
        "vote": "yes", "seconds": 615, "unknown": {"is": "ignored"}});
    let (service, requests) = service(
        Duration::ZERO,
        vec![ok(&json!({"v": 1, "items": [full, item(ONE)], "more": 1}))],
    );
    let suggestions = ask(&service, &[]).unwrap().suggestions;
    assert_eq!(ids(&suggestions), [TWO, ONE]);
    let first = &suggestions[0];
    assert_eq!(first.title.as_deref(), Some("A title"));
    assert_eq!(first.author.as_deref(), Some("Somebody"));
    assert_eq!(first.seconds, Some(615));
    assert_eq!(first.goal.as_deref(), Some("Edit a live take"));
    assert_eq!((first.step, first.vote), (Some(2), Some(Vote::Yes)));
    assert_eq!(suggestions[1].title, None);
    let asked = requests.recv().unwrap();
    assert!(asked.starts_with("POST /recommend "), "{asked}");
    assert!(
        asked
            .to_lowercase()
            .contains("authorization: bearer the key")
    );
    // Nothing of what was watched, when none of it was a suggestion.
    assert!(asked.ends_with(r#"{"limit":20,"v":1}"#), "{asked}");
}

#[test]
fn what_is_broken_in_a_reply_is_left_out() {
    let bad = [
        json!({"id": "short", "score": 1, "reason": "x"}),
        json!({"id": "with/slash1", "score": 1, "reason": "x"}),
        json!({"id": TWO, "score": 101, "reason": "x"}),
        json!({"id": TWO, "score": 1.5, "reason": "x"}),
        json!({"id": TWO, "score": 1}),
        json!({"id": TWO, "score": 1, "reason": "a\nb"}),
        json!({"id": TWO, "score": 1, "reason": "turned \u{202e}around"}),
        json!({"id": TWO, "score": 1, "reason": "x".repeat(161)}),
        json!("no object"),
        item(ONE),
        item(ONE),
    ];
    let reply = json!({"v": 1, "items": bad}).to_string();
    assert_eq!(ids(&parse(reply.as_bytes()).unwrap().suggestions), [ONE]);
    let odd = json!({"v": 1, "items": [{"id": ONE, "score": 1, "reason": "x", "step": 21, "seconds": 604801,
        "goal": 7, "learn": "", "vote": "maybe"}]});
    let odd = &parse(odd.to_string().as_bytes()).unwrap().suggestions[0];
    assert_eq!(
        (odd.step, &odd.goal, &odd.learn, odd.vote),
        (None, &None, &None, None)
    );
    assert_eq!(odd.seconds, None);
    let many: Vec<_> = (0..40).map(|i| item(&format!("video{i:06}"))).collect();
    let many = json!({"v": 1, "items": many}).to_string();
    assert_eq!(parse(many.as_bytes()).unwrap().suggestions.len(), 20);
}

#[test]
fn a_service_that_does_not_answer_well_suggests_nothing() {
    let good = json!({"v": 1, "items": [item(ONE)]}).to_string();
    let large = format!("{good}{}", " ".repeat(MAX_REPLY as usize));
    for (what, reply) in [
        (
            "another version",
            ok(&json!({"v": 2, "items": [item(ONE)]})),
        ),
        ("no list", ok(&json!({"v": 1}))),
        ("no JSON", http("200 OK", "application/json", "<html>")),
        ("another type", http("200 OK", "text/html", &good)),
        ("too much", http("200 OK", "application/json", &large)),
        (
            "an error",
            http("503 Service Unavailable", "application/json", &good),
        ),
        (
            "no right",
            http("401 Unauthorized", "application/json", &good),
        ),
        (
            "another address",
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\n\r\n"
                .into(),
        ),
        ("silence", String::new()),
    ] {
        let (service, _requests) = service(Duration::ZERO, vec![reply]);
        assert_eq!(ask(&service, &[]), None, "{what}");
    }
    let (good, _requests) = service(
        Duration::ZERO,
        vec![http("200 OK", "application/json", &good)],
    );
    assert_eq!(
        ids(&ask(&good, &[]).unwrap().suggestions),
        [ONE],
        "the same one is taken"
    );
    let gone = Service {
        address: {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        },
        ..Service::default()
    };
    assert_eq!(ask(&gone, &[]), None, "nobody is there");
}

#[test]
fn a_slow_service_is_not_waited_for() {
    let reply = ok(&json!({"v": 1, "items": [item(ONE)]}));
    let (service, _requests) = service(Duration::from_secs(4), vec![reply]);
    let began = Instant::now();
    assert_eq!(ask(&service, &[]), None);
    assert!(began.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_vote_is_kept_at_once_and_told_until_it_arrives() {
    let folder = tempfile::tempdir().unwrap();
    let mut votes = Votes::load(folder.path());
    votes.cast(ONE, Vote::Known).unwrap();
    votes.cast(TWO, Vote::Yes).unwrap();
    // The player was closed before anything was sent.
    let mut votes = Votes::load(folder.path());
    assert_eq!(
        (votes.of(ONE), votes.of(TWO)),
        (Some(Vote::Known), Some(Vote::Yes))
    );
    let waiting = votes.untold();
    assert_eq!(waiting.len(), 2);

    let (away, _requests) = service(
        Duration::ZERO,
        vec![http("503 Service Unavailable", "application/json", "{}")],
    );
    assert!(tell(&away, waiting.clone()).is_empty());

    let saved = ok(&json!({"v": 1, "saved": true}));
    let (here, requests) = service(Duration::ZERO, vec![saved.clone(), saved]);
    let told = tell(&here, waiting);
    assert_eq!(told.len(), 2);
    let asked: Vec<String> = requests.iter().take(2).collect();
    assert!(asked[0].starts_with("POST /feedback "));
    assert!(
        asked[0].ends_with(&format!(r#"{{"id":"{TWO}","v":1,"vote":"yes"}}"#)),
        "{}",
        asked[0]
    );
    // The viewer changed one of them meanwhile.
    votes.cast(TWO, Vote::Clear).unwrap();
    votes.told(&told).unwrap();
    let votes = Votes::load(folder.path());
    assert_eq!(votes.untold(), [(TWO.to_owned(), Vote::Clear)]);
    assert_eq!((votes.of(TWO), votes.knows(TWO)), (None, true));
}

#[test]
fn a_service_without_votes_is_not_told_for_ever() {
    let (service, _requests) = service(
        Duration::ZERO,
        vec![http("404 Not Found", "application/json", "{}")],
    );
    assert_eq!(tell(&service, vec![(ONE.into(), Vote::No)]).len(), 1);
}

#[test]
fn only_its_own_suggestions_are_told_as_watched() {
    let (service, requests) = service(Duration::ZERO, vec![ok(&json!({"v": 1, "items": []}))]);
    assert_eq!(ask(&service, &[ONE.to_owned()]), Some(Reply::default()));
    assert!(
        requests
            .recv()
            .unwrap()
            .ends_with(&format!(r#"{{"limit":20,"v":1,"watched":["{ONE}"]}}"#))
    );
}

#[test]
fn the_key_goes_only_where_nobody_listens() {
    for good in [
        "https://a.example",
        "https://a.example:8443/path",
        "http://127.0.0.1:8765",
    ] {
        assert_eq!(checked_address(good).as_deref(), Ok(good));
    }
    assert_eq!(
        checked_address(" https://a.example/ ").as_deref(),
        Ok("https://a.example")
    );
    for bad in [
        "",
        "a.example",
        "http://a.example",
        "http://192.168.1.2:80",
        "ftp://a.example",
        "https://me:word@a.example",
        "https://a.example/?q=1",
        "https://",
    ] {
        assert!(checked_address(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_service_is_remembered_for_this_viewer_alone_and_forgotten() {
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(Service::load(folder.path()), None);
    let service = Service {
        address: "https://a.example".into(),
        key: "secret".into(),
        on: true,
    };
    service.save(folder.path()).unwrap();
    assert_eq!(Service::load(folder.path()), Some(service));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let about = std::fs::metadata(folder.path().join(SERVICE_FILE)).unwrap();
        assert_eq!(about.permissions().mode() & 0o077, 0);
    }
    Service::remove(folder.path()).unwrap();
    Service::remove(folder.path()).unwrap();
    assert_eq!(Service::load(folder.path()), None);
}
