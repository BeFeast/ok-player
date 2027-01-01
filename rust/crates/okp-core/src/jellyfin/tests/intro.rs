//! #1914: the marks of the opening titles, asked of a server that answers in its own time.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const OTHER: &str = "61d0a6ed629f4ef78fbe19b4c451952b";
const CUT: &str = "71d0a6ed629f4ef78fbe19b4c451952b";
const LENGTH: f64 = 1_400.0;

type Marks = dyn Fn(&str) -> (u16, String) + Send + Sync;

/// Answers each request on a thread of its own, for as long as the test runs.
struct Host {
    url: String,
    asked: Arc<Mutex<Vec<Request>>>,
    /// The marks wait for this to be over, and nothing else does.
    thinks: Arc<AtomicBool>,
}

impl Host {
    fn start(marks: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (asked, thinks) = (
            Arc::<Mutex<Vec<_>>>::default(),
            Arc::<AtomicBool>::default(),
        );
        let host = Self {
            url,
            asked: asked.clone(),
            thinks: thinks.clone(),
        };
        let marks: Arc<Marks> = Arc::new(marks);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (marks, asked, thinks) = (marks.clone(), asked.clone(), thinks.clone());
                thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let request = read_request(&stream);
                    let path = request.line.split(' ').nth(1).unwrap().to_owned();
                    asked.lock().unwrap().push(request);
                    let (status, headers, body) = if path.starts_with("/MediaSegments/") {
                        while thinks.load(Ordering::SeqCst) {
                            thread::sleep(Duration::from_millis(1));
                        }
                        let (status, body) = marks(&path);
                        (status, "", body.into_bytes())
                    } else {
                        answer(&path)
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                        body.len()
                    )
                    .and_then(|()| stream.write_all(&body));
                });
            }
        });
        host
    }

    fn of_marks(&self) -> Vec<(String, String)> {
        let asked = self.asked.lock().unwrap();
        let of_marks = asked.iter().filter(|it| it.line.contains("MediaSegments"));
        of_marks
            .map(|it| (it.line.clone(), it.auth.clone()))
            .collect()
    }
}

fn answer(path: &str) -> (u16, &'static str, Vec<u8>) {
    let page = |value: Value| (200, "", value.to_string().into_bytes());
    let file = |id: &str| {
        json!({"Id":id,"Protocol":"File","SupportsDirectPlay":true,"SupportsTranscoding":true,
            "Container":"mkv","MediaStreams":[]})
    };
    if path == "/Users/AuthenticateByName" {
        (200, "", LOGIN.as_bytes().to_vec())
    } else if path.contains(&format!("/{OTHER}/PlaybackInfo")) {
        page(json!({"MediaSources":[file(OTHER), file(CUT)]}))
    } else if path.contains("/PlaybackInfo") {
        page(json!({"MediaSources":[file(ID)]}))
    } else if path.contains(".m3u8") {
        (200, "", b"#EXTM3U\n".to_vec())
    } else if path.starts_with("/Videos/") {
        (206, PROBE, vec![7])
    } else {
        page(json!({"Items":[
            {"Id":ID,"Name":"One","Type":"Movie"},{"Id":OTHER,"Name":"Two","Type":"Movie"}
        ],"TotalRecordCount":2}))
    }
}

fn intro(start: f64, end: f64) -> (u16, String) {
    let ticks = |at: f64| (at * 10_000_000.0) as i64;
    let mark = json!({"Id":CUT,"Type":"Intro","StartTicks":ticks(start),"EndTicks":ticks(end)});
    (200, json!({"Items":[mark]}).to_string())
}

fn open(client: &mut Jellyfin, ask: Value) -> (String, DirectStream) {
    let reply = request(client, ask);
    let stream = reply["stream"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    (stream.to_owned(), DirectStream::open(stream).unwrap())
}

fn first(client: &mut Jellyfin) -> (String, DirectStream) {
    open(client, json!({"action":"play","id":ID}))
}

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + SERVER_WAIT;
    while !done() {
        assert!(Instant::now() < end, "never happened: {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn button(location: &str, at: f64) -> Option<f64> {
    skip_intro(location, at, LENGTH, false)
}

#[test]
fn the_marks_come_on_their_own_and_nobody_waits_for_them() {
    let host = Host::start(|_| intro(30.0, 90.5));
    let mut client = signed_in(&host.url);
    host.thinks.store(true, Ordering::SeqCst);
    let (location, _stream) = first(&mut client);
    assert_eq!(
        host.of_marks(),
        [],
        "a shell without the button asks nothing"
    );
    assert_eq!(button(&location, 40.0), None);
    until("the marks are asked for", || !host.of_marks().is_empty());
    // The server still thinks about them. The next film is listed and opens meanwhile.
    let page = request(&mut client, json!({"action":"resume"}));
    assert_eq!(page["items"][0]["id"], ID);
    drop(first(&mut client));
    assert_eq!(button(&location, 40.0), None);
    host.thinks.store(false, Ordering::SeqCst);
    until("the button", || button(&location, 40.0) == Some(90.5));
    assert_eq!(button(&location, 20.0), None);
    assert_eq!(skip_intro(&location, 40.0, LENGTH, true), Some(90.5));
    assert_eq!(button(&location, 90.5), None);
    let asked = host.of_marks();
    assert_eq!(asked.len(), 1, "once for each opening");
    let (line, auth) = &asked[0];
    let path = format!("GET /MediaSegments/{ID}?includeSegmentTypes=Intro ");
    assert!(line.starts_with(&path), "{line}");
    assert!(auth.contains("private-token") && !line.contains("private-token"));
}

#[test]
fn a_late_answer_is_for_the_film_it_was_asked_for_and_for_no_other() {
    let host = Host::start(|path| match path.contains(ID) {
        true => intro(0.0, 60.0),
        false => intro(100.0, 160.0),
    });
    let mut client = signed_in(&host.url);
    host.thinks.store(true, Ordering::SeqCst);
    let (before, stream) = first(&mut client);
    assert_eq!(button(&before, 10.0), None);
    until("the first is asked for", || host.of_marks().len() == 1);
    drop(stream);
    let (location, stream) = open(
        &mut client,
        json!({"action":"play","id":OTHER,"version":CUT}),
    );
    assert_eq!(button(&location, 10.0), None);
    until("the second is asked for", || host.of_marks().len() == 2);
    host.thinks.store(false, Ordering::SeqCst);
    until("the button of the second", || {
        button(&location, 110.0) == Some(160.0)
    });
    assert_eq!(button(&location, 10.0), None, "not the titles of the first");
    assert_eq!(button(&before, 10.0), None, "that one is closed");
    // An edition has its own clock, so its own marks count.
    let asked = host.of_marks();
    assert!(asked[1].0.contains(&format!("/MediaSegments/{CUT}?")));
    drop(stream);
    assert_eq!(button(&location, 110.0), None);
}

#[test]
fn without_marks_there_is_no_button_and_the_account_stays() {
    for (status, body) in [
        (404, ""),
        (401, ""),
        (403, ""),
        (500, "<html>"),
        (200, "nonsense"),
        (200, r#"{"Items":[]}"#),
    ] {
        let host = Host::start(move |_| (status, body.to_owned()));
        let mut client = signed_in(&host.url);
        let (location, _stream) = first(&mut client);
        assert_eq!(button(&location, 10.0), None);
        until("the marks are asked for", || !host.of_marks().is_empty());
        // The answer is read by now or in a moment. Neither brings a button.
        for _ in 0..50 {
            assert_eq!(button(&location, 10.0), None, "{status} {body}");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(host.of_marks().len(), 1, "it is not asked over and over");
        let page = request(&mut client, json!({"action":"resume"}));
        assert_eq!(page["items"][0]["id"], ID, "{status}: {page}");
    }
}

#[test]
fn a_tv_asks_with_the_address_that_it_plays_until_it_stops() {
    let host = Host::start(|_| intro(0.0, 60.0));
    let mut client = signed_in(&host.url);
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":ID,"start":0.0,"hdr":false,"safe":false}),
    );
    let location = reply["stream"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    until("the button", || button(location, 10.0) == Some(60.0));
    assert!(
        host.of_marks()[0]
            .0
            .contains(&format!("/MediaSegments/{ID}?"))
    );
    request(&mut client, json!({"action":"tvstop"}));
    assert_eq!(button(location, 10.0), None);
}
