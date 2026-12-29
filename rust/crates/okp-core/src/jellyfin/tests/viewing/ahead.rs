//! A place reaches the disk whatever another request waits for (#1661), and nothing is written
//! that the queue would not have written.
use super::*;
use crate::jellyfin::{Places, film_begins, film_event};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

type Answers = Vec<(u16, Vec<u8>, &'static str)>;
/// A request that changes what is kept, for the folder of the places.
type Change = fn(&Path) -> Value;

fn rows(items: &Value) -> (u16, Vec<u8>, &'static str) {
    (200, json!({"Items":items}).to_string().into_bytes(), "")
}

fn edit() -> (u16, Vec<u8>, &'static str) {
    (200, original(&["edit"]), "")
}

fn stamp() -> (u16, Vec<u8>, &'static str) {
    (200, serde_json::to_vec(&progress(3120)).unwrap(), "")
}

/// The film as a shelf lists it. Nobody has seen any of it.
fn unseen() -> Value {
    let mut row = movie();
    row["UserData"] = json!({"PlaybackPositionTicks":0,"Played":false});
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    row
}

/// The answers to a sign-in, a shelf and the opening of the film there.
fn opened() -> Answers {
    vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        edit(),
        (206, vec![0], PROBE),
    ]
}

fn policy(dir: &Path, show_adult: bool, private: bool) -> Value {
    json!({"action":"visibility","show_adult":show_adult,"private_libraries":[],
        "viewing":{"directory":dir},"private_session":private})
}

fn shelf() -> Value {
    json!({"action":"resume","browse":true})
}

fn play(client: &mut Jellyfin) -> Value {
    let play = request(client, json!({"action":"play","id":ID}));
    assert!(play["stream"].is_string(), "{play}");
    play["stream"].clone()
}

/// The film is open, and no place of it is kept yet.
fn opens(dir: &Path, url: &str) -> (Jellyfin, Places, Value) {
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, url);
    request(&mut client, policy(dir, true, false));
    request(&mut client, shelf());
    let stream = play(&mut client);
    (client, places, stream)
}

/// What a shell does first with a request.
fn ahead(places: &Places, payload: &Value) -> Option<Value> {
    places.ahead(payload.to_string().as_bytes())
}

/// A sample that was written at once, and nothing is left to ask.
fn written(places: &Places, sample: &Value) {
    let reply = ahead(places, sample).unwrap();
    assert_eq!(reply, json!({"saved":true}));
}

/// A request that has to go through the queue. Returns it as it is sent then.
fn queued(places: &Places, payload: Value) -> Value {
    let reply = ahead(places, &payload).unwrap();
    assert!(reply["ask"].is_u64(), "{reply}");
    assert_eq!(reply.as_object().unwrap().len(), 1, "only asks: {reply}");
    let mut payload = payload;
    payload["ask"] = reply["ask"].clone();
    payload
}

fn paused(stream: &Value, position: f64) -> Value {
    let mut sample = observe(stream, position, false);
    sample["playing"] = false.into();
    sample
}

fn cleared(dir: &Path) {
    let event = json!({"event":"cleared","directory":dir,"streams":[],"signed_in":true});
    assert!(film_event(event.to_string().as_bytes()));
}

/// Every place kept in `dir`.
fn kept(dir: &Path) -> Vec<f64> {
    let files = fs::read_dir(dir).unwrap();
    let books = files.map(|file| fs::read(file.unwrap().path()).unwrap());
    books
        .map(|book| serde_json::from_slice::<Value>(&book).unwrap())
        .flat_map(|book| book["marks"].as_array().unwrap().clone())
        .map(|mark| mark["position"].as_f64().unwrap())
        .collect()
}

#[test]
fn a_place_is_on_disk_while_another_request_waits_for_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.push((200, page(), ""));
    let (asked, is_asked) = mpsc::channel();
    let (answer, may_answer) = mpsc::channel::<()>();
    let mut calls = 0;
    let (url, _) = serve_with_hook(answers, move |_| {
        calls += 1;
        if calls == 5 {
            asked.send(()).unwrap();
            may_answer.recv_timeout(SERVER_WAIT).unwrap();
        }
    });
    let (mut client, places, stream) = opens(dir.path(), &url);
    let hangs = thread::spawn(move || request(&mut client, json!({"action":"history"})));
    is_asked.recv_timeout(SERVER_WAIT).unwrap();

    written(&places, &observe(&stream, 400.0, false));
    written(&places, &observe(&stream, 1834.0, true));
    assert_eq!(kept(dir.path()), [1834.0]);
    assert!(!hangs.is_finished(), "the request did not hang");

    answer.send(()).unwrap();
    let history = hangs.join().unwrap();
    assert!(history["error"].is_null(), "{history}");
    assert_eq!(kept(dir.path()), [1834.0]);
}

/// This is why every sample goes ahead and not the last one alone.
#[test]
fn a_stop_keeps_the_place_only_of_a_film_that_was_seen_playing() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([edit(), (206, vec![0], PROBE)]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, places, stream) = opens(dir.path(), &url);
    let alone = ahead(&places, &observe(&stream, 1834.0, true)).unwrap();
    assert_eq!(alone, json!({}));
    assert!(kept(dir.path()).is_empty());

    let stream = play(&mut client);
    written(&places, &observe(&stream, 400.0, false));
    written(&places, &observe(&stream, 1834.0, true));
    assert_eq!(kept(dir.path()), [1834.0]);
}

/// The film of a saved row, which nobody follows before the server has answered.
fn row(dir: &Path, url: &str) -> (Jellyfin, Places, Value) {
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, url);
    let profile = request(&mut client, policy(dir, true, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    (client, places, stream)
}

#[test]
fn a_newer_place_waits_behind_an_older_one_that_asks_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        edit(),
        edit(), // only for a film that was let go too early
    ]);
    let (mut client, places, stream) = row(dir.path(), &url);
    let first = queued(&places, observe(&stream, 600.0, false));
    let second = queued(&places, observe(&stream, 650.0, false));
    assert_eq!(request(&mut client, first)["saved"], true);
    let stop = queued(&places, observe(&stream, 700.0, true));
    request(&mut client, second);
    assert_eq!(request(&mut client, stop)["saved"], true);
    assert_eq!(kept(dir.path()), [700.0]);
}

#[test]
fn a_film_that_the_server_has_answered_for_goes_ahead() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        edit(),
    ]);
    let (mut client, places, stream) = row(dir.path(), &url);
    let first = queued(&places, observe(&stream, 600.0, false));
    assert_eq!(request(&mut client, first)["saved"], true);
    written(&places, &observe(&stream, 700.0, true));
    assert_eq!(kept(dir.path()), [700.0]);
}

#[test]
fn an_older_place_does_not_replace_a_newer_one_of_the_same_film_at_another_address() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        rows(&json!([unseen()])),
        edit(),
        (206, vec![0], PROBE),
        edit(),
    ]);
    let (mut client, places, saved_row) = row(dir.path(), &url);
    request(&mut client, shelf());
    let stream = play(&mut client);
    let first = queued(&places, observe(&saved_row, 600.0, false));
    let older = queued(&places, observe(&saved_row, 700.0, true));
    assert_eq!(request(&mut client, first)["saved"], true);
    written(&places, &observe(&stream, 1800.0, false));
    let reply = request(&mut client, older);
    assert_eq!(reply["saved"], true, "{reply}");
    assert_eq!(kept(dir.path()), [1800.0]);
}

#[test]
fn nothing_is_written_between_a_change_of_the_account_or_the_policy_and_its_answer() {
    let mut adult = unseen();
    adult["Tags"] = json!(["Adult"]);
    let changes: [(Change, Answers); 4] = [
        (|dir| policy(dir, true, true), vec![]),
        (
            |dir| policy(dir, false, false),
            vec![rows(&json!([])), rows(&json!([adult]))],
        ),
        (|_| json!({"action":"logout"}), vec![(204, vec![], "")]),
        (|_| json!({"action":"disconnect"}), vec![]),
    ];
    for (change, more) in changes {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = opened();
        answers.extend(more);
        let (url, _) = serve_with_headers(answers);
        let (mut client, places, stream) = opens(dir.path(), &url);
        written(&places, &observe(&stream, 1200.0, false));
        let change = queued(&places, change(dir.path()));
        let stop = queued(&places, observe(&stream, 4800.0, true));
        assert_eq!(kept(dir.path()), [1200.0], "{change}");
        request(&mut client, change.clone());
        let late = request(&mut client, stop);
        assert!(late["saved"].is_null(), "{change}: {late}");
        assert_eq!(kept(dir.path()), [1200.0], "{change}");
    }
}

#[test]
fn a_change_that_failed_or_was_never_sent_does_not_hold_up_places_for_ever() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([
        (500, vec![], ""), // the libraries, for the policy
        rows(&json!([unseen()])),
        edit(),
        (206, vec![0], PROBE),
    ]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, places, _) = opens(dir.path(), &url);
    let failing = queued(&places, policy(dir.path(), false, false));
    let failed = request(&mut client, failing);
    assert!(failed["error"].is_string(), "{failed}");
    // The shell tries again.
    let again = queued(&places, policy(dir.path(), true, false));
    let allowed = request(&mut client, again);
    assert_eq!(allowed["writable"], true, "{allowed}");
    request(&mut client, shelf());
    let stream = play(&mut client);
    written(&places, &observe(&stream, 400.0, false));

    // The shell lets go of this one. The next number says that it is over.
    queued(&places, json!({"action":"retainviewing","days":30}));
    let next = queued(&places, paused(&stream, 500.0));
    assert_eq!(request(&mut client, next)["saved"], true);
    written(&places, &observe(&stream, 600.0, true));
    assert_eq!(kept(dir.path()), [600.0]);
}

#[test]
fn a_change_that_failed_is_over() {
    let root = tempfile::tempdir().unwrap();
    let (dir, away) = (root.path().join("viewing"), root.path().join("away"));
    fs::create_dir(&dir).unwrap();
    let (url, _) = serve_with_headers(opened());
    let (mut client, places, stream) = opens(&dir, &url);
    let clear = queued(&places, json!({"action":"clearviewing"}));
    fs::rename(&dir, &away).unwrap(); // like a network drive
    let failed = request(&mut client, clear);
    assert!(failed["error"].is_string(), "{failed}");
    fs::rename(&away, &dir).unwrap();
    written(&places, &observe(&stream, 4.0, false));
    assert_eq!(kept(&dir), [4.0]);
}

#[test]
fn a_film_the_new_policy_was_not_asked_about_waits_for_that_answer_once() {
    for allowed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut listed = unseen();
        if !allowed {
            listed["Tags"] = json!(["Adult"]);
        }
        let mut answers = opened();
        answers.extend([rows(&json!([])), rows(&json!([listed]))]);
        let (url, _) = serve_with_headers(answers);
        let (mut client, places, stream) = opens(dir.path(), &url);
        written(&places, &observe(&stream, 1200.0, false));
        let change = queued(&places, policy(dir.path(), false, false));
        let reply = request(&mut client, change);
        assert!(reply["error"].is_null(), "{reply}");

        let first = queued(&places, paused(&stream, 2400.0));
        assert_eq!(kept(dir.path()), [1200.0], "nobody has allowed it yet");
        let reply = request(&mut client, first);
        assert_eq!(reply["saved"] == true, allowed, "{reply}");
        if allowed {
            written(&places, &observe(&stream, 4800.0, true));
            assert_eq!(kept(dir.path()), [4800.0]);
        } else {
            assert_eq!(kept(dir.path()), [1200.0]);
        }
    }
}

/// As from the phone, which shares the client and not the queue.
#[test]
fn a_request_without_a_number_does_not_end_the_wait_for_another_one() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(opened());
    let (mut client, places, stream) = opens(dir.path(), &url);
    written(&places, &observe(&stream, 1200.0, false));
    let private = queued(&places, policy(dir.path(), true, true));
    let other = request(&mut client, json!({"action":"retainviewing","days":30}));
    assert!(other["error"].is_null(), "{other}");
    let stop = queued(&places, observe(&stream, 4800.0, true));
    request(&mut client, private);
    request(&mut client, stop);
    assert_eq!(kept(dir.path()), [1200.0]);
}

#[test]
fn a_film_that_begins_behind_a_clearing_that_waits_is_kept_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(opened());
    let (mut client, places, stream) = opens(dir.path(), &url);
    cleared(dir.path());
    let clear = queued(&places, json!({"action":"clearviewing"}));
    film_begins(stream.as_str().unwrap());
    let begins = queued(&places, observe(&stream, 4.0, false));
    request(&mut client, clear);
    let reply = request(&mut client, begins);
    assert_eq!(reply["saved"], true, "{reply}");
    assert_eq!(kept(dir.path()), [4.0]);
}

#[test]
fn a_sample_from_before_the_viewer_cleared_the_places_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        edit(),
    ]);
    let (mut client, places, stream) = row(dir.path(), &url);
    let before = queued(&places, observe(&stream, 600.0, false));
    cleared(dir.path());
    let late = request(&mut client, before);
    assert!(late["saved"].is_null(), "{late}");
    assert!(kept(dir.path()).is_empty());
}

#[test]
fn a_film_that_opens_while_the_viewer_clears_begins_without_the_old_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let (places, folder) = (client.places(), dir.path().to_owned());
    let (url, _) = serve_with_hook(
        vec![
            (200, account(1), ""),
            (200, page(), ""),
            edit(),
            (206, vec![0], PROBE),
            stamp(),
        ],
        move |call| {
            if call.line.contains("/UserData") {
                cleared(&folder);
                // The next film of the queue begins meanwhile.
                queued(&places, observe(&json!("okpjellyfin://next"), 1.0, false));
            }
        },
    );
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    request(&mut client, json!({"action":"consent","enabled":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(play["resumeAt"], 0.0, "{play}");
    ahead(&places, &observe(&play["stream"], 4.0, false)).unwrap();
    assert_eq!(kept(dir.path()), [4.0]);
}

/// The film is stopped at 3200 with progress sharing on. `between` comes after its place was
/// written and before the queue gets to it.
fn shared(between: fn(&mut Jellyfin), reported: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = vec![
        (200, account(1), ""),
        (200, page(), ""),
        edit(),
        (206, vec![0], PROBE),
        stamp(),
    ];
    if reported {
        answers.extend([edit(), stamp(), (204, vec![], "")]);
    }
    // A real sign-out takes the next place, so that no report goes unnoticed.
    answers.push((204, vec![], ""));
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    let (url, calls) = serve_with_hook(answers, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    request(&mut client, json!({"action":"consent","enabled":true}));
    let stream = play(&mut client);
    written(&places, &observe(&stream, 3190.0, false));
    let mut stop = observe(&stream, 3200.0, true);
    let reply = ahead(&places, &stop).unwrap();
    assert_eq!(reply["saved"], true, "{reply}");
    stop["ask"] = reply["ask"].clone();
    assert!(stop["ask"].is_u64(), "the server is to hear of it: {reply}");
    assert_eq!(kept(dir.path()), [3200.0]);
    assert_eq!(count.load(Ordering::SeqCst), 5, "nobody was asked for that");

    between(&mut client);
    let told = request(&mut client, stop);
    let expected = if reported {
        json!({"saved":true,"reported":true})
    } else {
        json!({"saved":true})
    };
    assert_eq!(told, expected);
    request(&mut client, json!({"action":"logout"}));
    let calls = calls.join().unwrap();
    let posts = calls
        .iter()
        .filter(|call| call.line.contains("/Sessions/Playing"));
    assert_eq!(posts.count(), usize::from(reported));
    assert_eq!(kept(dir.path()), [3200.0]);
}

#[test]
fn the_report_follows_the_place_and_can_still_be_cancelled() {
    shared(|_| {}, true);
    shared(|client| client.report_cancellation().cancel(), false);
    shared(
        |client| {
            request(client, json!({"action":"consent","enabled":false}));
        },
        false,
    );
}

#[test]
fn a_stop_that_cannot_be_written_is_told_at_once() {
    let root = tempfile::tempdir().unwrap();
    let (dir, away) = (root.path().join("viewing"), root.path().join("away"));
    fs::create_dir(&dir).unwrap();
    let (url, _) = serve_with_headers(opened());
    let (_client, places, stream) = opens(&dir, &url);
    written(&places, &observe(&stream, 1200.0, false));
    fs::rename(&dir, &away).unwrap(); // like a network drive
    let missed = ahead(&places, &paused(&stream, 1300.0)).unwrap();
    assert!(missed["error"].is_string(), "{missed}");
    assert_eq!(missed["watching"], true);
    let stopped = ahead(&places, &observe(&stream, 1400.0, true)).unwrap();
    assert!(stopped["error"].is_string(), "{stopped}");
    assert_eq!(stopped["expired"], false);
    for key in ["ask", "unknown", "watching"] {
        assert!(stopped[key].is_null(), "{stopped}");
    }
}

#[test]
fn other_requests_go_on_unchanged() {
    let places = Jellyfin::default().places();
    for request in [
        r#"{"action":"history"}"#,
        r#"{"action":"observe"}"#,
        r#"{"action":"visibility"}"#, // not one the client can read, so it would never be over
        "no request",
    ] {
        assert!(places.ahead(request.as_bytes()).is_none(), "{request}");
    }
}

/// Every mark in `dir`, the last place first.
fn marks(dir: &Path) -> Vec<Value> {
    let file = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let book: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    book["marks"].as_array().unwrap().clone()
}

#[test]
fn an_older_place_of_another_edition_stays_behind_the_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let two = || (200, original(&["edit", "cut"]), "");
    let mut listed = unseen();
    let info: Value = serde_json::from_slice(&two().1).unwrap();
    listed["MediaSources"] = info["MediaSources"].clone();
    listed["MediaSourceCount"] = json!(2);
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([listed])),
        rows(&json!([listed])),
        two(),
        (206, vec![0], PROBE),
        two(),
    ]);
    let (mut client, places, saved_row) = row(dir.path(), &url);
    request(&mut client, shelf());
    let play = request(
        &mut client,
        json!({"action":"play","id":ID,"version":"cut"}),
    );
    let first = queued(&places, observe(&saved_row, 600.0, false));
    let older = queued(&places, observe(&saved_row, 700.0, true));
    assert_eq!(request(&mut client, first)["saved"], true);
    written(&places, &observe(&play["stream"], 1800.0, false));
    thread::sleep(Duration::from_millis(1100)); // the marks know whole seconds
    assert_eq!(request(&mut client, older)["saved"], true);
    let marks = marks(dir.path());
    assert_eq!(kept(dir.path()), [1800.0, 700.0]);
    assert!(
        marks[1]["when"].as_u64() <= marks[0]["when"].as_u64(),
        "the older one has the later time: {marks:?}"
    );
}

#[test]
fn a_question_from_before_the_clearing_does_not_keep_the_film_out_that_began_anew() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let (places, folder) = (client.places(), dir.path().to_owned());
    let (tell, told) = mpsc::channel();
    let (stream_is, stream) = mpsc::channel::<Value>();
    let mut asked = 0;
    let (url, _) = serve_with_hook(
        vec![
            (200, account(1), ""),
            rows(&json!([unseen()])),
            (503, vec![], ""),
            edit(),
        ],
        move |_| {
            asked += 1;
            if asked == 3 {
                let stream = stream.recv_timeout(SERVER_WAIT).unwrap();
                let name = stream.as_str().unwrap();
                let event = json!({"event":"cleared","directory":folder,"streams":[name],
                    "signed_in":true});
                assert!(film_event(event.to_string().as_bytes()));
                let clear = queued(&places, json!({"action":"clearviewing"}));
                film_begins(name);
                let begins = queued(&places, observe(&stream, 4.0, false));
                tell.send((clear, begins)).unwrap();
            }
        },
    );
    let places = client.places();
    login(&mut client, &url);
    let profile = request(&mut client, policy(dir.path(), true, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    stream_is.send(stream.clone()).unwrap();
    let before = queued(&places, observe(&stream, 600.0, false));
    let failed = request(&mut client, before);
    assert_eq!(failed["watching"], true, "{failed}");
    let (clear, begins) = told.recv_timeout(SERVER_WAIT).unwrap();
    request(&mut client, clear);
    let reply = request(&mut client, begins);
    assert_eq!(reply["saved"], true, "{reply}");
    assert_eq!(kept(dir.path()), [4.0]);
}

#[test]
fn a_sample_that_came_while_the_policy_was_away_is_not_written_after_a_clearing() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let (places, folder) = (client.places(), dir.path().to_owned());
    let (tell, told) = mpsc::channel();
    let (stream_is, stream) = mpsc::channel::<Value>();
    let mut answers = opened();
    answers.extend([rows(&json!([])), rows(&json!([unseen()]))]);
    let (url, _) = serve_with_hook(answers, move |call| {
        if call.line.contains("/UserViews") {
            let stream = stream.recv_timeout(SERVER_WAIT).unwrap();
            let playing = queued(&places, observe(&stream, 600.0, false));
            let stop = queued(&places, observe(&stream, 620.0, true));
            cleared(&folder);
            tell.send([playing, stop]).unwrap();
        }
    });
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, shelf());
    let stream = play(&mut client);
    stream_is.send(stream.clone()).unwrap();
    let change = queued(&places, policy(dir.path(), false, false));
    let reply = request(&mut client, change);
    assert!(reply["error"].is_null(), "{reply}");
    for sample in told.recv_timeout(SERVER_WAIT).unwrap() {
        assert_eq!(request(&mut client, sample), json!({}));
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());

    // The viewer starts the same film again, which has been open all the time.
    film_begins(stream.as_str().unwrap());
    written(&places, &observe(&stream, 4.0, false));
    assert_eq!(kept(dir.path()), [4.0]);
}

#[test]
fn a_sample_that_was_asked_about_at_the_clearing_ends_without_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let (places, folder) = (client.places(), dir.path().to_owned());
    let mut answers = opened();
    answers.extend([rows(&json!([])), rows(&json!([unseen()]))]);
    let (url, _) = serve_with_hook(answers, move |call| {
        if call.line.contains(&format!("ids={ID}")) {
            cleared(&folder);
            // The next film of the queue begins meanwhile.
            queued(&places, observe(&json!("okpjellyfin://next"), 1.0, false));
        }
    });
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, shelf());
    let stream = play(&mut client);
    written(&places, &observe(&stream, 1200.0, false));
    let change = queued(&places, policy(dir.path(), false, false));
    request(&mut client, change);
    let stop = queued(&places, observe(&stream, 4800.0, true));
    assert_eq!(request(&mut client, stop), json!({}));
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

/// The answer whether the server may be told, as the next start reads it.
fn shares(dir: &Path) -> bool {
    let mut files = fs::read_dir(dir).unwrap();
    let book: Value =
        serde_json::from_slice(&fs::read(files.next().unwrap().unwrap().path()).unwrap()).unwrap();
    book["sync"].as_bool().unwrap()
}

fn consent(enabled: bool) -> Value {
    json!({"action":"consent","enabled":enabled})
}

/// Sharing is on, and nothing plays.
fn shared_account(dir: &Path, more: Answers) -> (Jellyfin, Places) {
    let mut answers = vec![(200, account(1), "")];
    answers.extend(more);
    let (url, _) = serve_with_headers(answers);
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, policy(dir, true, false));
    let yes = queued(&places, consent(true));
    assert_eq!(request(&mut client, yes)["sync"], true);
    assert!(shares(dir));
    (client, places)
}

#[test]
fn a_consent_that_is_taken_back_is_on_disk_at_once_whatever_the_session_waits_for() {
    let dir = tempfile::tempdir().unwrap();
    let (asked, is_asked) = mpsc::channel();
    let (answer, may_answer) = mpsc::channel::<()>();
    let mut calls = 0;
    let answers = vec![(200, account(1), ""), (200, page(), ""), (204, vec![], "")];
    let (url, _) = serve_with_hook(answers, move |_| {
        calls += 1;
        if calls == 2 {
            asked.send(()).unwrap();
            may_answer.recv_timeout(SERVER_WAIT).unwrap();
        }
    });
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, consent(true));
    let hangs = thread::spawn(move || {
        request(&mut client, json!({"action":"history"}));
        client
    });
    is_asked.recv_timeout(SERVER_WAIT).unwrap();
    // Nothing is left to send, so neither closing nor signing out can lose it.
    assert_eq!(
        ahead(&places, &consent(false)).unwrap(),
        json!({"sync":false})
    );
    assert!(!shares(dir.path()));
    let leaves = queued(&places, json!({"action":"logout"}));
    answer.send(()).unwrap();
    let mut client = hangs.join().unwrap();
    request(&mut client, leaves);
    assert!(!shares(dir.path()));
}

#[test]
fn the_last_decision_about_sharing_counts_in_whatever_order_they_are_carried_out() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, places) = shared_account(dir.path(), vec![]);
    // On, and off at once: the first one still waits.
    let yes = queued(&places, consent(true));
    assert_eq!(ahead(&places, &consent(false)).unwrap()["sync"], false);
    assert_eq!(request(&mut client, yes), json!({"sync":false}));
    assert!(!shares(dir.path()));

    // Off, and on again.
    assert_eq!(ahead(&places, &consent(false)).unwrap()["sync"], false);
    let yes = queued(&places, consent(true));
    assert_eq!(request(&mut client, yes), json!({"sync":true}));
    assert!(shares(dir.path()));

    // On, off and on.
    let first = queued(&places, consent(true));
    ahead(&places, &consent(false)).unwrap();
    let last = queued(&places, consent(true));
    assert_eq!(request(&mut client, first)["sync"], false);
    assert_eq!(request(&mut client, last)["sync"], true);
    assert!(shares(dir.path()));
}

/// The document is read for the new policy at about this moment.
#[test]
fn a_consent_that_is_taken_back_while_the_policy_is_away_stays_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let (places, folder) = (client.places(), dir.path().to_owned());
    let answers = vec![(200, account(1), ""), rows(&json!([]))];
    let (url, _) = serve_with_hook(answers, move |call| {
        if call.line.contains("/UserViews") {
            assert_eq!(
                ahead(&places, &consent(false)).unwrap(),
                json!({"sync":false})
            );
            assert!(!shares(&folder));
        }
    });
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, consent(true));
    let change = queued(&places, policy(dir.path(), false, false));
    let reply = request(&mut client, change);
    assert_eq!(reply["sync"], false, "{reply}");
    assert!(reply["revokePending"].is_null(), "{reply}");
    assert!(!shares(dir.path()));
}

#[test]
fn a_consent_that_cannot_be_taken_back_on_disk_is_not_used_again() {
    let root = tempfile::tempdir().unwrap();
    let (dir, away) = (root.path().join("viewing"), root.path().join("away"));
    fs::create_dir(&dir).unwrap();
    let (mut client, places) = shared_account(&dir, vec![]);
    fs::rename(&dir, &away).unwrap(); // like a network drive
    let failed = ahead(&places, &consent(false)).unwrap();
    assert!(
        failed["error"].is_string() && failed["ask"].is_null(),
        "{failed}"
    );
    assert_eq!(failed["revokePending"], true);
    fs::rename(&away, &dir).unwrap();
    let yes = queued(&places, consent(true));
    assert_eq!(request(&mut client, yes)["revokePending"], true);
    let policy = queued(&places, policy(&dir, true, false));
    assert_eq!(request(&mut client, policy)["sync"], false);
    assert!(!shares(&dir));
}

/// The next account is on its way. What is decided now is not about the one that is left.
#[test]
fn a_decision_behind_another_sign_in_is_about_that_account() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, places) = shared_account(dir.path(), vec![(204, vec![], "")]);
    let leaves = queued(&places, json!({"action":"logout"}));
    let no = queued(&places, consent(false));
    assert!(shares(dir.path()));
    request(&mut client, leaves);
    request(&mut client, no);
    assert!(shares(dir.path()));
}

/// The film played to its end and goes on from its start.
fn round(stream: &Value) -> Value {
    let mut sample = observe(stream, 7200.0, false);
    sample["finished"] = true.into();
    sample
}

/// The film is open and the server hears of it. What it says of the film comes from `answers`.
fn told_to_the_server(
    dir: &Path,
    answers: Answers,
) -> (Jellyfin, Places, Value, thread::JoinHandle<Vec<Request>>) {
    let mut all = vec![
        (200, account(1), ""),
        (200, page(), ""),
        edit(),
        (206, vec![0], PROBE),
        stamp(),
    ];
    all.extend(answers);
    let (url, calls) = serve_with_headers(all);
    let mut client = Jellyfin::default();
    let places = client.places();
    login(&mut client, &url);
    request(&mut client, scope_of(dir));
    request(&mut client, json!({"action":"history"}));
    request(&mut client, json!({"action":"consent","enabled":true}));
    let stream = play(&mut client);
    (client, places, stream, calls)
}

fn scope_of(dir: &Path) -> Value {
    policy(dir, true, false)
}

/// What the server says of the film after `count` viewings.
fn seen(count: u64) -> (u16, Vec<u8>, &'static str) {
    let mut data = progress(0);
    data["Played"] = true.into();
    data["PlayCount"] = count.into();
    data["LastPlayedDate"] = format!("2099-01-0{count}T00:00:00Z").into();
    (200, serde_json::to_vec(&data).unwrap(), "")
}

fn posts(calls: thread::JoinHandle<Vec<Request>>) -> Vec<Value> {
    let calls = calls.join().unwrap();
    let posts = calls.iter().filter(|call| call.line.contains("Playing/"));
    posts
        .map(|call| call.body["PositionTicks"].clone())
        .collect()
}

/// #1760: a server that fails at the end of a round loses that report, and not the film.
#[test]
fn a_report_that_fails_between_two_rounds_does_not_end_the_following() {
    let dir = tempfile::tempdir().unwrap();
    let ok = (204, vec![], "");
    let (mut client, _, stream, calls) = told_to_the_server(
        dir.path(),
        vec![
            edit(),
            stamp(),
            (500, vec![], ""),
            edit(),
            stamp(),
            ok,
            seen(2),
        ],
    );
    request(&mut client, observe(&stream, 7190.0, false));
    let failed = request(&mut client, round(&stream));
    assert!(failed["error"].is_string(), "{failed}");
    assert_eq!(failed["watching"], true, "{failed}");
    let next = request(&mut client, observe(&stream, 20.0, false));
    assert!(next["error"].is_null(), "{next}");
    let told = request(&mut client, round(&stream));
    assert_eq!(told["reported"], true, "{told}");
    assert_eq!(posts(calls), [72_000_000_000u64; 2]);
}

/// Two rounds of a short film can wait for one slow server.
#[test]
fn a_round_that_waited_is_compared_with_what_the_one_before_it_left() {
    let dir = tempfile::tempdir().unwrap();
    let ok = (204, vec![], "");
    let (mut client, places, stream, calls) = told_to_the_server(
        dir.path(),
        vec![
            edit(),
            stamp(),
            ok.clone(),
            seen(2),
            edit(),
            seen(2),
            ok,
            seen(3),
        ],
    );
    request(&mut client, observe(&stream, 7190.0, false));
    // Both are on disk, and both reports still wait.
    let waiting = [(); 2].map(|()| {
        let mut sample = round(&stream);
        sample["ask"] = ahead(&places, &sample).unwrap()["ask"].clone();
        assert!(sample["ask"].is_u64());
        sample
    });
    for sample in waiting {
        let told = request(&mut client, sample);
        assert_eq!(told["reported"], true, "{told}");
    }
    assert_eq!(posts(calls), [72_000_000_000u64; 2]);
}
