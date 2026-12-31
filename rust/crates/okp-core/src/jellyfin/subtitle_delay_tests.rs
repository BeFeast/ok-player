//! #1880: each subtitle of a film has its own delay.

use super::*;
use serde_json::Value;
use std::path::Path;

const FULL: (i32, &str) = (3, "eng");
const HEARING: (i32, &str) = (5, "eng");

fn on_disk(folder: &Path) -> Value {
    let text = std::fs::read(folder.join("jellyfin-subtitles.json")).unwrap();
    serde_json::from_slice::<Value>(&text).unwrap()["film"].clone()
}

fn write(folder: &Path, entry: &Value) {
    let text = json!({"film": entry}).to_string();
    std::fs::write(folder.join("jellyfin-subtitles.json"), text).unwrap();
}

impl Player {
    /// The film with a track of its own and two files of the server.
    fn film_of(folder: &Path) -> Self {
        let mut player = Self::of(folder, "");
        player.open(&["fra"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        player
    }

    fn rests(&mut self) {
        self.look();
        self.look();
    }
}

#[test]
fn a_subtitle_begins_with_its_own_delay_and_gets_it_back() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.choose(Some(3));
    assert_eq!(player.now.delay, 0.0, "it was never moved");
    player.set_delay(0.5);
    player.choose(Some(1));
    assert_eq!(player.now.delay, 0.0);
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0);
    player.choose(None);
    assert_eq!(player.now.delay, 0.0, "nothing is on");
    player.choose(Some(3));
    assert_eq!(player.now.delay, 0.5);

    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(3), 0.5));
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0, "after a restart too");
    player.set_delay(0.0);
    player.rests();
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(2), 0.0));
    player.choose(Some(3));
    assert_eq!(player.now.delay, 0.5, "Reset is for the one that is on");
}

#[test]
fn a_delay_that_is_overtaken_by_the_next_subtitle_stays_with_its_own() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    // The key is still held, and the engine tells of everything at once.
    player.at_once = false;
    player.set_delay(-2.0);
    player.choose(Some(3));
    player.answer();
    player.look();
    player.answer();
    assert_eq!((player.on(), player.now.delay), (Some(3), 0.0));
    player.rests();
    player.memory.settle(Some(&player.now));
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(3), 0.0));
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0);
}

#[test]
fn the_first_subtitle_decides_and_without_it_the_second() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.choose_second(Some(3));
    assert_eq!(player.now.delay, -2.0);
    player.choose(None);
    assert_eq!((player.both(), player.now.delay), ((None, Some(3)), 0.0));
    player.set_delay(1.0);
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0);
    player.choose_second(None);
    player.choose(Some(3));
    assert_eq!(player.now.delay, 1.0);
}

#[test]
fn an_entry_of_before_gives_its_delay_to_what_was_on() {
    let russian = json!({"sidecar":{"index":7,"language":"rus"}});
    let inside = json!({"embedded":{"id":1,"language":"fra"}});
    // What was on, its delay, and then the delays of the three.
    for (pick, delay, wanted) in [
        (russian.clone(), -2.0, [0.0, 0.0, -2.0]),
        (inside, -2.0, [-2.0, 0.0, 0.0]),
        // It is not there any more, and nobody else gets the delay.
        (
            json!({"embedded":{"id":9,"language":"fra"}}),
            -2.0,
            [0.0; 3],
        ),
        (russian, 0.0, [0.0; 3]),
    ] {
        let folder = tempfile::tempdir().unwrap();
        write(
            folder.path(),
            &json!({"used":1.5,"pick":pick,"delay":delay}),
        );
        let mut player = Player::film_of(folder.path());
        for (id, wanted) in (1..).zip(wanted) {
            player.choose(Some(id));
            assert_eq!(player.now.delay, wanted, "{pick} {id}");
        }
        let mut player = Player::film_of(folder.path());
        for (id, wanted) in (1..).zip(wanted) {
            player.choose(Some(id));
            assert_eq!(player.now.delay, wanted, "again: {pick} {id}");
        }
    }
}

#[test]
fn a_delay_of_before_with_nothing_on_goes_to_the_first_one_that_is_chosen() {
    for pick in [json!({"off":{}}), Value::Null] {
        let folder = tempfile::tempdir().unwrap();
        write(folder.path(), &json!({"used":1.5,"pick":pick,"delay":-2.0}));
        let mut player = Player::of(folder.path(), "");
        player.open(&[]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        assert_eq!(player.now.delay, -2.0, "as before");
        assert_eq!(on_disk(folder.path())["delay"], -2.0);
        player.choose(Some(2));
        assert_eq!(player.now.delay, -2.0);
        player.choose(Some(1));
        assert_eq!(player.now.delay, 0.0);
        player.choose(Some(2));
        assert_eq!(player.now.delay, -2.0);
    }
    let folder = tempfile::tempdir().unwrap();
    write(folder.path(), &json!({"used":1.5,"delay":0}));
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    assert_eq!(player.now.delay, 0.0);
}

/// It turned on a track of the film by itself, and the viewer saw the delay on that one.
#[test]
fn a_delay_of_before_stays_with_what_the_film_turned_on() {
    let folder = tempfile::tempdir().unwrap();
    write(folder.path(), &json!({"used":1.5,"delay":-2.0}));
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(1), -2.0));
    player.choose(Some(2));
    assert_eq!(player.now.delay, 0.0);
    player.choose(Some(1));
    assert_eq!(player.now.delay, -2.0);
}

#[test]
fn an_older_player_reads_and_writes_its_one_delay_and_loses_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.choose(Some(3));
    player.set_delay(0.5);
    player.rests();
    let mut entry = on_disk(folder.path());
    assert_eq!(entry["delay"], 0.5, "of the one that is on");
    // It moves that one, and chooses the other without a change of the delay.
    entry["delay"] = json!(3.0);
    write(folder.path(), &entry);
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(3), 3.0));
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0);
    let mut entry = on_disk(folder.path());
    assert_eq!(entry["delay"], -2.0);
    entry["pick"] = json!({"off":{}});
    write(folder.path(), &entry);
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (None, 0.0));
    player.choose(Some(3));
    assert_eq!(player.now.delay, 3.0);
}

#[test]
fn a_file_that_has_another_number_now_keeps_its_delay() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::of(folder.path(), "");
    player.server = vec![listed(FULL, 0), listed(HEARING, 1)];
    player.open(&[]);
    player.arrive_all(&[FULL, HEARING]);
    player.choose(Some(1));
    player.set_delay(-2.0);
    player.choose(Some(2));
    player.set_delay(0.5);
    player.rests();
    // One was added at the server, and has the number of the full text.
    let (hebrew, full, hearing) = ((3, "heb"), (4, "eng"), (6, "eng"));
    let mut player = Player::of(folder.path(), "");
    player.server = vec![listed(hebrew, 0), listed(full, 0), listed(hearing, 1)];
    player.open(&[]);
    player.arrive_all(&[hebrew, full, hearing]);
    for (id, wanted) in [(1, 0.0), (2, -2.0), (3, 0.5)] {
        player.choose(Some(id));
        assert_eq!(player.now.delay, wanted, "{id}");
    }
}

#[test]
fn the_delays_of_a_private_session_are_written_nowhere() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.rests();
    let before = on_disk(folder.path());
    player.now.film = Film::Nobody;
    player.set_delay(4.0);
    player.choose(Some(3));
    assert_eq!(player.now.delay, 0.0);
    player.set_delay(5.0);
    player.choose(Some(2));
    assert_eq!(player.now.delay, 4.0, "they hold while the film is open");
    player.rests();
    assert_eq!(on_disk(folder.path()), before);
    // After it, a choice does not tell of them either.
    player.film("film");
    player.choose(Some(3));
    assert_eq!(player.now.delay, 5.0);
    player.rests();
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(3), 0.0));
    player.choose(Some(2));
    assert_eq!(player.now.delay, -2.0);
}

#[test]
fn a_film_that_opened_in_a_private_session_does_not_reset_what_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.rests();
    let mut player = Player::of(folder.path(), "");
    player.now.film = Film::Nobody;
    player.open(&["fra"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.film("film");
    player.choose(Some(3));
    player.choose(Some(2));
    player.rests();
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(2), -2.0));
    player.choose(Some(3));
    assert_eq!(player.now.delay, 0.0);
}

#[test]
fn a_cleared_history_takes_all_delays_along() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.rests();
    player.set_delay(-3.0); // on its way to the disk
    player.clear();
    player.choose(Some(3));
    player.set_delay(1.0);
    player.rests();
    assert!(!folder.path().join("jellyfin-subtitles.json").exists());
    let mut player = Player::film_of(folder.path());
    for id in 1..4 {
        player.choose(Some(id));
        assert_eq!(player.now.delay, 0.0);
    }
}

#[test]
fn two_players_with_one_film_keep_the_delays_of_each_other() {
    let folder = tempfile::tempdir().unwrap();
    let old = json!({"used":1.5,"pick":{"embedded":{"id":1,"language":"fra"}},"delay":3.0});
    write(folder.path(), &old);
    let mut first = Player::film_of(folder.path());
    let mut second = Player::film_of(folder.path());
    first.choose(Some(2));
    second.choose(Some(3));
    first.set_delay(-2.0);
    second.set_delay(0.5);
    first.rests();
    second.rests();
    let mut player = Player::film_of(folder.path());
    for (id, wanted) in [(1, 3.0), (2, -2.0), (3, 0.5)] {
        player.choose(Some(id));
        assert_eq!(player.now.delay, wanted, "{id}");
    }
}

/// The same text at another address is the same subtitle.
#[test]
fn an_added_file_is_known_by_its_text() {
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let file = folder.path().join(name);
        std::fs::write(&file, text).unwrap();
        file.to_str().unwrap().to_owned()
    };
    let (mine, copy) = (file("a.srt", "one"), file("b.srt", "one"));
    let other = file("c.srt", "two");
    let mut player = Player::film_of(folder.path());
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.add_file(&mine);
    assert_eq!(player.now.delay, 0.0);
    player.set_delay(1.5);
    player.rests();
    assert_eq!(
        on_disk(folder.path())["delay"],
        -2.0,
        "it is not there again"
    );
    let mut player = Player::film_of(folder.path());
    assert_eq!((player.on(), player.now.delay), (Some(2), -2.0));
    player.add_file(&other);
    assert_eq!(player.now.delay, 0.0);
    player.add_file(&copy);
    assert_eq!(player.now.delay, 1.5);
}

#[test]
fn a_stored_subtitle_is_picked_by_hash_and_restores_its_delay() {
    use crate::jellyfin::{SubtitleEdition, SubtitleOrigin};
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("local.srt");
    std::fs::write(&file, "One").unwrap();
    let edition = SubtitleEdition {
        account: "account".into(),
        item: "movie".into(),
        edition: "edition".into(),
    };
    let mut player = Player::of(folder.path(), "");
    player.now.film = known(&edition.key());
    let (open, _) = player
        .memory
        .choices
        .open_subtitle_edition(&edition, false)
        .unwrap()
        .unwrap();
    let saved = player
        .memory
        .choices
        .store_subtitle(&open, &file, SubtitleOrigin::Added, "eng", false)
        .unwrap()
        .unwrap();
    player.open(&["fra"]);
    player.add_file(file.to_str().unwrap());
    player.set_delay(1.5);
    player.rests();
    let index: Value = serde_json::from_slice(
        &std::fs::read(folder.path().join("jellyfin-subtitles.json")).unwrap(),
    )
    .unwrap();
    let entry = &index[&edition.key()];
    assert_eq!(entry["pick"], json!({"kept":{"id":saved.id}}));
    assert_eq!(entry["delay"], 1.5);
    assert_eq!(entry["delayOf"], format!("f:{}", saved.id));

    let mut reopened = Player::of(folder.path(), "");
    reopened.now.film = known(&edition.key());
    reopened.now.stored_pending = true;
    reopened.open(&["fra"]);
    let id = reopened.add(saved.path.to_str().unwrap(), Some("eng"));
    reopened.now.stored_pending = false;
    reopened.look();
    assert_eq!((reopened.on(), reopened.now.delay), (Some(id), 1.5));
}
