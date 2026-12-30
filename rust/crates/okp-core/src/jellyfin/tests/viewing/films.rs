//! Which places stay out of the history, whichever address the film has (#1476).
use super::*;
use crate::jellyfin::{film_begins, film_event, film_in_private, film_in_public, keeps_place};
use std::fs;

/// A signed-in client with places in `dir`, and a server that offers the film at every address.
fn signed_in(dir: &tempfile::TempDir, user: u128, more: usize) -> (Jellyfin, Value, String) {
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let mut answers = vec![(200, account(user), "")];
    for _ in 0..more {
        answers.push((200, rows.clone(), ""));
        answers.push((200, original(&["edit"]), ""));
    }
    let (url, _) = serve_with_headers(answers);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(dir, false))["playlistProfile"].clone();
    (client, profile, url)
}

fn places(dir: &tempfile::TempDir) -> usize {
    fs::read_dir(dir.path())
        .unwrap()
        .map(|file| serde_json::from_slice(&fs::read(file.unwrap().path()).unwrap()).unwrap())
        .map(|book: Value| book["marks"].as_array().unwrap().len())
        .sum()
}

#[test]
fn a_film_that_was_open_at_the_clearing_is_kept_again_once_it_begins_anew() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, profile, _) = signed_in(&dir, 1, 2);
    let first = saved_film(&mut client, &profile);
    // It is only shown: no client follows it, so none can mark it.
    let open = json!({"event":"cleared","directory":dir.path(),"streams":[first],"signed_in":true});
    assert!(film_event(open.to_string().as_bytes()));
    let refused = request(&mut client, observe(&first, 600.0, false));
    assert_eq!(refused["unknown"], true, "{refused}");
    assert_eq!(places(&dir), 0);

    film_begins(first.as_str().unwrap());
    // It has been asked for the first time: the server has one answer for that.
    let kept = request(&mut client, observe(&first, 5.0, false));
    assert_eq!(kept["saved"], true, "{kept}");
}

#[test]
fn a_private_film_stays_out_at_its_next_address() {
    let _player = crate::jellyfin::tests::again::only_player();
    let dir = tempfile::tempdir().unwrap();
    let (mut client, profile, _) = signed_in(&dir, 1, 2);
    let first = saved_film(&mut client, &profile);
    let first = first.as_str().unwrap();
    assert!(!film_in_private(first, 600.0, false), "only shown");
    assert!(!film_in_private(first, 600.5, false));
    film_in_public(first);
    assert!(!film_in_private(first, 900.0, false), "another session");
    assert!(keeps_place(first));
    assert!(film_in_private(first, 990.0, false), "sought while paused");
    assert!(!keeps_place(first));
    film_in_public(first);
    assert!(
        !keeps_place(first),
        "the end of the session is no new begin"
    );
    film_begins(first);
    assert!(keeps_place(first));
    assert!(film_in_private(first, 990.0, true), "it plays");
}

#[test]
fn a_clearing_takes_every_account_and_no_client_writes_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut clients = Vec::new();
    for user in [1, 2] {
        let (mut client, profile, _) = signed_in(&dir, user, 1);
        assert_eq!(
            request(&mut client, json!({"action":"consent","enabled":true}))["sync"],
            true
        );
        let stream = saved_film(&mut client, &profile);
        // A server that is asked for the place there has none to give.
        let kept = request(&mut client, observe(&stream, 600.0, false));
        assert_eq!(kept["saved"], true, "{kept}");
        clients.push((client, stream));
    }
    assert_eq!(places(&dir), 2);
    fs::write(dir.path().join("history.json"), b"{\"marks\":[]}").unwrap();
    // Nothing is open. The clients have not heard of it yet, and one film stops only now.
    let clear = |signed_in| {
        let event =
            json!({"event":"cleared","directory":dir.path(),"streams":[],"signed_in":signed_in});
        film_event(event.to_string().as_bytes())
    };
    assert!(clear(true));
    assert_eq!(places(&dir), 0);
    for (client, stream) in &mut clients {
        let late = request(client, observe(stream, 700.0, true));
        assert!(late["saved"].is_null(), "{late}");
        let more = request(client, json!({"action":"retainviewing","days":30}));
        assert!(more["error"].is_null(), "{more}");
    }
    assert_eq!(places(&dir), 0);
    let agreed = fs::read_dir(dir.path()).unwrap().filter(|file| {
        let text = fs::read_to_string(file.as_ref().unwrap().path()).unwrap();
        text.contains("\"sync\":true")
    });
    assert_eq!(agreed.count(), 2, "the answers of a signed-in viewer stay");
    assert!(clear(false));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "history.json");
}

#[test]
fn a_film_that_was_being_opened_at_the_clearing_is_kept_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    // The shell has not started it yet, so it names no open film.
    let event = json!({"event":"cleared","directory":dir.path(),"streams":[],"signed_in":true});
    assert!(film_event(event.to_string().as_bytes()));
    request(&mut client, json!({"action":"clearviewing"}));
    film_begins(play["stream"].as_str().unwrap());
    let kept = request(&mut client, observe(&play["stream"], 4.0, false));
    assert_eq!(kept["saved"], true, "{kept}");
    let file = fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap();
    let book: Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
    assert_eq!(book["marks"][0]["position"], 4.0);
}
