//! A new content policy over a film that plays (#1606), and a film that the viewer chose before
//! the policy that opens it (#1605).
use super::*;
use crate::jellyfin::{awaits_opening, film_event, is_withdrawn_song, outlives_policy};
use std::fs;
use std::path::Path;

const NOT_KEPT: &str = "Your place in this film is not kept from here on.";
const NOT_LISTED: &str = "This title is not in your Jellyfin library now.";

type Answers = Vec<(u16, Vec<u8>, &'static str)>;

fn rows(items: &Value) -> (u16, Vec<u8>, &'static str) {
    (200, json!({"Items":items}).to_string().into_bytes(), "")
}

/// The film as a shelf lists it. Nobody has seen any of it.
fn unseen() -> Value {
    let mut row = movie();
    row["UserData"] = json!({"PlaybackPositionTicks":0,"Played":false});
    row
}

fn for_adults() -> Value {
    let mut row = unseen();
    row["Tags"] = json!(["Adult"]);
    row
}

/// The answers to a sign-in, a shelf and the opening of the film there.
fn opened() -> Answers {
    vec![
        (200, account(1), ""),
        rows(&json!([unseen()])),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
    ]
}

/// The film plays from the library, and its place at 1200 is kept.
fn plays(dir: &Path, url: &str) -> (Jellyfin, Value) {
    let mut client = Jellyfin::default();
    login(&mut client, url);
    request(&mut client, policy(dir, true, false));
    request(&mut client, json!({"action":"resume","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let stream = play["stream"].clone();
    let kept = request(&mut client, observe(&stream, 1200.0, false));
    assert_eq!(kept["saved"], true, "{kept}");
    (client, stream)
}

fn policy(dir: &Path, show_adult: bool, private: bool) -> Value {
    json!({"action":"visibility","show_adult":show_adult,"private_libraries":[],
        "viewing":{"directory":dir},"private_session":private})
}

/// Every place kept in `dir`, whoever it belongs to.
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
fn a_film_the_new_policy_allows_keeps_its_place_to_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.push(rows(&json!([]))); // the libraries, for the policy
    answers.push(rows(&json!([movie()])));
    let (url, calls) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    let reply = request(&mut client, policy(dir.path(), false, false));
    assert!(reply["error"].is_null(), "{reply}");
    // The policy is asked about it once.
    request(&mut client, observe(&stream, 2400.0, false));
    let stopped = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert_eq!(kept(dir.path()), [4800.0]);
    let calls = calls.join().unwrap();
    assert!(calls[5].line.contains(&format!("ids={ID}")));
    assert!(calls.iter().all(|call| !call.line.contains("/Sessions/")));
}

/// The hours of the account end as the new policy is there, before the film was asked for.
#[test]
fn a_film_under_a_new_policy_is_not_asked_for_every_second_outside_the_hours() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.push(rows(&json!([]))); // the libraries, for the policy
    answers.push((403, vec![], ""));
    answers.push(rows(&json!([movie()])));
    let (url, calls) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    request(&mut client, policy(dir.path(), false, false));
    for second in 0..5 {
        let at = 2400.0 + f64::from(second);
        let reply = request(&mut client, observe(&stream, at, false));
        assert_eq!(reply["error"], Failure::AccountClosed.message(), "{reply}");
        assert_eq!(reply["watching"], true, "{reply}");
    }
    let stopped = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert_eq!(calls.join().unwrap().len(), 7);
}

/// The film plays with progress sharing on, the policy changes as the Mac app does it, and the
/// film is closed at 4800. `during` runs while the server is asked for the new policy.
fn shared_over_a_policy(
    before: impl FnOnce(&mut Jellyfin),
    during: impl Fn(&crate::jellyfin::ReportCancellation) + Send + 'static,
    reports_it: bool,
) -> (Value, Vec<Request>) {
    let dir = tempfile::tempdir().unwrap();
    let stamp = || (200, serde_json::to_vec(&progress(3120)).unwrap(), "");
    let edit = || (200, original(&["edit"]), "");
    let mut answers = vec![
        (200, account(1), ""),
        (200, page(), ""),
        edit(),
        (206, vec![0], PROBE),
        stamp(),
        rows(&json!([])), // the libraries, for the policy
        rows(&json!([movie()])),
    ];
    if reports_it {
        answers.extend([edit(), stamp(), (204, vec![], "")]);
    }
    // A real sign-out takes the next place, so that no report goes unnoticed.
    answers.push((204, vec![], ""));
    let mut client = Jellyfin::default();
    let reports = client.report_cancellation();
    let hook = client.report_cancellation();
    let (url, calls) = serve_with_hook(answers, move |call| {
        if call.line.contains("/UserViews") {
            during(&hook);
        }
    });
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, json!({"action":"history"}));
    request(&mut client, json!({"action":"consent","enabled":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 3190.0, false));
    before(&mut client);
    reports.cancel();
    request(&mut client, policy(dir.path(), false, false));
    let stop = request(&mut client, observe(&play["stream"], 4800.0, true));
    assert_eq!(
        kept(dir.path()),
        [4800.0],
        "the Mac has its place in any case"
    );
    request(&mut client, json!({"action":"logout"}));
    (stop, calls.join().unwrap())
}

fn posts(calls: &[Request]) -> usize {
    let posts = |call: &&Request| call.line.contains("/Sessions/Playing");
    calls.iter().filter(posts).count()
}

#[test]
fn a_film_that_goes_on_under_the_new_policy_is_reported_when_it_ends() {
    let (stop, calls) = shared_over_a_policy(|_| {}, |_| {}, true);
    assert_eq!(stop, json!({"saved":true,"reported":true}));
    assert_eq!(posts(&calls), 1);
    let sent = &calls[calls.len() - 2];
    assert!(sent.line.contains("/Sessions/Playing/Stopped"));
    assert_eq!(sent.body["PositionTicks"], 48_000_000_000_u64);
}

#[test]
fn a_report_cancelled_while_the_policy_is_on_its_way_stays_cancelled() {
    let (stop, calls) = shared_over_a_policy(|_| {}, |reports| reports.cancel(), false);
    assert_eq!(stop, json!({"saved":true}));
    assert_eq!(posts(&calls), 0);
}

#[test]
fn a_new_policy_does_not_turn_sharing_on_again() {
    let off = |client: &mut Jellyfin| {
        request(client, json!({"action":"consent","enabled":false}));
    };
    let (stop, calls) = shared_over_a_policy(off, |_| {}, false);
    assert_eq!(stop, json!({"saved":true}));
    assert_eq!(posts(&calls), 0);
}

#[test]
fn a_film_the_new_policy_hides_is_not_followed_and_that_is_said_without_its_name() {
    for answer in [json!([for_adults()]), json!([])] {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = opened();
        answers.extend([rows(&json!([])), rows(&answer)]);
        let (url, _) = serve_with_headers(answers);
        let (mut client, stream) = plays(dir.path(), &url);
        request(&mut client, policy(dir.path(), false, false));
        let said = request(&mut client, observe(&stream, 2400.0, false));
        assert_eq!(said, json!({"error":NOT_KEPT,"expired":false}));
        // Later samples are refused without a word, and ask the server nothing.
        let later = request(&mut client, observe(&stream, 4800.0, true));
        assert_eq!(later["unknown"], true, "{later}");
        assert_eq!(kept(dir.path()), [1200.0]);
    }
}

#[test]
fn nothing_is_said_of_a_hidden_film_that_is_closed_already() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([rows(&json!([])), rows(&json!([for_adults()]))]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    request(&mut client, policy(dir.path(), false, false));
    let closed = request(&mut client, observe(&stream, 2400.0, true));
    assert_eq!(closed["unknown"], true, "{closed}");
    assert_eq!(kept(dir.path()), [1200.0]);
}

#[test]
fn a_private_policy_ends_the_following_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(opened());
    let (mut client, stream) = plays(dir.path(), &url);
    request(&mut client, policy(dir.path(), true, true));
    let private = request(&mut client, observe(&stream, 2400.0, false));
    assert!(private["error"].is_string(), "{private}");
    request(&mut client, policy(dir.path(), true, false));
    let after = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(after["unknown"], true, "{after}");
    assert_eq!(kept(dir.path()), [1200.0]);
}

#[test]
fn a_private_policy_that_did_not_get_through_ends_the_following_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([
        (503, vec![], ""),
        rows(&json!([])),
        rows(&json!([unseen()])),
    ]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    let failed = request(&mut client, policy(dir.path(), false, true));
    assert!(failed["error"].is_string(), "{failed}");
    let reply = request(&mut client, policy(dir.path(), false, false));
    assert!(reply["error"].is_null(), "{reply}");
    let after = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(after["unknown"], true, "{after}");
    assert_eq!(kept(dir.path()), [1200.0]);
}

#[test]
fn a_place_cleared_while_the_policy_is_on_its_way_is_not_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.push(rows(&json!([])));
    let folder = dir.path().to_owned();
    let (url, _) = serve_with_hook(answers, move |call| {
        if call.line.contains("/UserViews") {
            // The event names no film, so only the client can know that this one was open.
            let event = json!({"event":"cleared","directory":folder,"streams":[],"signed_in":true});
            assert!(film_event(event.to_string().as_bytes()));
        }
    });
    let (mut client, stream) = plays(dir.path(), &url);
    request(&mut client, policy(dir.path(), false, false));
    let after = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(after["unknown"], true, "{after}");
    assert!(kept(dir.path()).is_empty());
}

#[test]
fn a_server_that_is_away_for_a_moment_costs_no_place() {
    temporary_policy_failure(503);
}

#[test]
fn narrow_1667_closed_hours_cost_no_place() {
    temporary_policy_failure(403);
}

fn temporary_policy_failure(status: u16) {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([
        (status, vec![], ""), // the policy does not get through
        rows(&json!([])),
        (503, vec![], ""), // nor the question about the film
        rows(&json!([])),  // the policy once more
        rows(&json!([movie()])),
    ]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    let refused = request(&mut client, policy(dir.path(), false, false));
    assert!(refused["error"].is_string(), "{refused}");
    for at in [2400.0, 2401.0] {
        let waits = request(&mut client, observe(&stream, at, false));
        assert_eq!(waits["watching"], true, "{waits}");
        let reason = if status == 403 && at == 2400.0 {
            Failure::AccountClosed
        } else {
            Failure::Unavailable
        };
        assert_eq!(waits["error"], reason.message(), "{waits}");
        assert_eq!(kept(dir.path()), [1200.0]);
        request(&mut client, policy(dir.path(), false, false));
    }
    let saved = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(saved["saved"], true, "{saved}");
    assert_eq!(kept(dir.path()), [4800.0]);
}

#[test]
fn another_account_does_not_take_the_film_over() {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = opened();
    answers.extend([(204, vec![], ""), (200, account(2), "")]);
    let (url, _) = serve_with_headers(answers);
    let (mut client, stream) = plays(dir.path(), &url);
    request(&mut client, json!({"action":"logout"}));
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    let after = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(after["unknown"], true, "{after}");
    assert_eq!(kept(dir.path()), [1200.0]);
}

#[test]
fn a_saved_row_ends_with_its_policy_and_a_library_film_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([row])),
        (200, original(&["edit"]), ""),
        rows(&json!([row])),
        all_folders(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let public = policy(dir.path(), true, false);
    let profile = request(&mut client, public.clone())["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    assert!(!outlives_policy(stream.as_str().unwrap()));
    request(&mut client, observe(&stream, 1200.0, false));
    saved_film(&mut client, &profile); // another queue: the address is dead before the policy
    request(&mut client, public);
    let after = request(&mut client, observe(&stream, 4800.0, true));
    assert_eq!(after["unknown"], true, "{after}");
    assert_eq!(kept(dir.path()), [1200.0]);

    assert!(outlives_policy("okpjellyfin://one/Jellyfin.mkv"));
    assert!(!outlives_policy("okpjellyfin://one/Music.audio"));
    assert!(!outlives_policy("https://example.com/film.mkv"));
}

#[test]
fn a_film_chosen_before_the_public_policy_opens_after_it_at_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let two = || (200, original(&["edit", "cut"]), "");
    let mut listed = unseen();
    listed["MediaSourceCount"] = json!(2);
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([listed])),
        two(),
        (206, vec![0], PROBE),
        // The next start of the player, signed in during a private session.
        (200, account(1), ""),
        rows(&json!([listed])),
        rows(&json!([listed])),
        two(),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, json!({"action":"resume","browse":true}));
    let play = request(
        &mut client,
        json!({"action":"play","id":ID,"version":"cut"}),
    );
    request(&mut client, observe(&play["stream"], 1199.0, false));
    request(&mut client, observe(&play["stream"], 1200.0, true));

    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, true));
    request(&mut client, json!({"action":"recent","browse":true}));
    request(&mut client, policy(dir.path(), true, false));
    // Without the question the client opens only what it listed, as before.
    let refused = request(&mut client, json!({"action":"play","id":ID}));
    assert!(refused["error"].is_string(), "{refused}");
    let play = request(&mut client, json!({"action":"play","id":ID,"lookup":true}));
    assert_eq!(play["resumeAt"], 1200.0, "{play}");
    assert_eq!(play["version"], "cut", "the edition its place is in");
    request(&mut client, observe(&play["stream"], 1201.0, false));
    let saved = request(&mut client, observe(&play["stream"], 1300.0, true));
    assert_eq!(saved["saved"], true, "{saved}");
    assert_eq!(kept(dir.path()), [1300.0]);
    calls.join().unwrap();
}

#[test]
fn a_film_the_policy_hides_is_not_opened_by_its_id() {
    for answer in [json!([for_adults()]), json!([])] {
        let dir = tempfile::tempdir().unwrap();
        // The server has no answer for the opening itself.
        let (url, calls) =
            serve_with_headers(vec![(200, account(1), ""), rows(&json!([])), rows(&answer)]);
        let mut client = Jellyfin::default();
        login(&mut client, &url);
        let ask = json!({"action":"play","id":ID,"lookup":true});
        let early = request(&mut client, ask.clone());
        assert!(early["error"].is_string(), "no policy yet: {early}");
        request(&mut client, policy(dir.path(), false, false));
        let reply = request(&mut client, ask);
        assert_eq!(
            reply,
            json!({"error":NOT_LISTED,"expired":false,"policyRefusal":true})
        );
        assert_eq!(calls.join().unwrap().len(), 3);
    }
}

#[test]
fn a_film_opened_by_its_id_in_a_private_session_starts_at_zero_and_leaves_no_trace() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, true));
    let play = request(&mut client, json!({"action":"play","id":ID,"lookup":true}));
    assert!(play["stream"].is_string(), "{play}");
    assert!(play["resumeAt"].is_null(), "{play}");
    assert!(request(&mut client, observe(&play["stream"], 60.0, true))["error"].is_string());
    assert!(dir.path().read_dir().unwrap().next().is_none());
    let asked = &calls.join().unwrap()[1].line;
    assert!(asked.contains("enableUserData=false"), "{asked}");
}

/// #1618: the shelf that lists it may be there before the history, which names the edition.
#[test]
fn a_listed_film_opens_in_the_edition_its_place_was_kept_in() {
    let dir = tempfile::tempdir().unwrap();
    let two = || (200, original(&["edit", "cut"]), "");
    let mut listed = unseen();
    listed["MediaSourceCount"] = json!(2);
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(&json!([listed])),
        two(),
        (206, vec![0], PROBE),
        two(),
        (206, vec![0], PROBE),
        two(),
        two(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, policy(dir.path(), true, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let ask = json!({"action":"play","id":ID,"version":"cut"});
    let play = request(&mut client, ask);
    request(&mut client, observe(&play["stream"], 1199.0, false));
    request(&mut client, observe(&play["stream"], 1200.0, true));

    let ask = json!({"action":"play","id":ID,"lookup":true});
    let play = request(&mut client, ask);
    assert_eq!(play["version"], "cut", "{play}");
    assert_eq!(play["resumeAt"], 1200.0);
    // The first of them, as asked for, and as every shell that does not look up.
    for ask in [
        json!({"action":"play","id":ID,"lookup":true,"edition":""}),
        json!({"action":"play","id":ID}),
    ] {
        let play = request(&mut client, ask);
        assert_eq!(play["versions"][0]["id"], "edit", "{play}");
    }
}

#[test]
fn a_policy_takes_back_an_address_that_was_not_opened_yet() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(opened());
    let (mut client, stream) = plays(dir.path(), &url);
    let stream = stream.as_str().unwrap();
    assert!(awaits_opening(stream));
    assert!(!awaits_opening("okpjellyfin://another/Jellyfin.mkv"));
    request(&mut client, policy(dir.path(), true, false));
    assert!(!awaits_opening(stream));
    assert!(is_withdrawn_song("okpjellyfin://gone/Music.audio"));
    assert!(!is_withdrawn_song(stream));
}
