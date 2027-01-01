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

/// Whoever is the first to write is not the first to have moved it.
#[test]
fn a_delay_that_is_written_late_is_kept_beside_that_of_another_player() {
    for same in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut first = Player::film_of(folder.path());
        let mut second = Player::film_of(folder.path());
        first.choose(Some(2));
        second.choose(Some(if same { 2 } else { 3 }));
        for (player, delay) in [(&mut first, -2.0), (&mut second, 0.5)] {
            player.now.asked_delay = delay;
            player.now.delay = delay;
            player.memory.asked(Request::Delay, &player.now);
        }
        second.rests();
        first.rests();
        let mut player = Player::film_of(folder.path());
        let now = player.now.delay;
        assert_eq!(now, 0.5, "of what the second player has on");
        player.choose(Some(2));
        let wanted = if same { 0.5 } else { -2.0 };
        assert_eq!(player.now.delay, wanted, "the newer one of one subtitle");
    }
}

/// Each writes a 0 for the twin that it did not touch.
#[test]
fn two_players_that_move_one_twin_each_lose_neither() {
    let twins = [(8, "eng"), (9, "eng")];
    for first_writes_first in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let opens = || {
            let mut player = Player::of(folder.path(), "");
            player.server = twins.map(|it| listed(it, 0)).to_vec();
            player.open(&[]);
            player.arrive_all(&twins);
            player
        };
        let mut players = [opens(), opens()];
        for (player, id) in players.iter_mut().zip(1..) {
            player.choose(Some(id));
        }
        for (player, delay) in players.iter_mut().zip([1.0, 2.0]) {
            player.now.asked_delay = delay;
            player.now.delay = delay;
            player.memory.asked(Request::Delay, &player.now);
        }
        if !first_writes_first {
            players.reverse();
        }
        for player in &mut players {
            player.rests();
        }
        let mut player = opens();
        for (id, wanted) in [(1, 1.0), (2, 2.0)] {
            player.choose(Some(id));
            assert_eq!(player.now.delay, wanted, "{first_writes_first}: {id}");
        }
    }
}

/// The viewer moved the second one, and the first goes back to 0 only for its sake.
#[test]
fn a_twin_that_another_player_has_moved_since_is_not_reset() {
    let folder = tempfile::tempdir().unwrap();
    for (since, wanted) in [(0.4, 0.0), (0.9, 0.9)] {
        let delays = json!({"s:8:eng:0": since, "s:9:eng:0": 0.5});
        write(
            folder.path(),
            &json!({"used":1.5,"delay":0.0,"delays":delays}),
        );
        let mut choices = SubtitleChoices::at(folder.path().join("jellyfin-subtitles.json"));
        let moved = |before, now, is_own| Delta {
            before: Some(before),
            now: Some(now),
            is_own,
        };
        let changes = [
            ("s:8:eng:0", moved(0.4, 0.0, false)),
            ("s:9:eng:0", moved(0.5, 0.7, true)),
        ];
        let changes = changes.map(|(name, it)| (name.to_owned(), it));
        choices.keep_delays("film", changes.into(), None, time());
        let delays = json!({"s:8:eng:0": wanted, "s:9:eng:0": 0.7});
        assert_eq!(on_disk(folder.path())["delays"], delays);
    }
}

/// It knows one delay, and the film stays open in the newer player meanwhile.
#[test]
fn what_an_older_player_moves_while_the_film_is_open_is_kept() {
    for moves in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut player = Player::film_of(folder.path());
        player.choose(Some(2));
        player.set_delay(1.0);
        player.rests();
        let mut entry = on_disk(folder.path());
        entry["delay"] = json!(3.0);
        entry["used"] = json!(time());
        write(folder.path(), &entry);
        player.choose(Some(3));
        if moves {
            player.set_delay(0.5);
        }
        player.rests();
        let mut player = Player::film_of(folder.path());
        for (id, wanted) in [(2, 3.0), (3, if moves { 0.5 } else { 0.0 })] {
            player.choose(Some(id));
            assert_eq!(player.now.delay, wanted, "{moves}: {id}");
        }
    }
}

/// Only a second subtitle is on, and another one is chosen after an older player has moved the first.
#[test]
fn what_an_older_player_moves_goes_to_the_second_that_was_on() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(None);
    player.choose_second(Some(2));
    player.set_delay(1.0);
    player.rests();
    let mut entry = on_disk(folder.path());
    assert_eq!(entry["delay"], 1.0, "of the one that is on alone");
    entry["delay"] = json!(3.0);
    entry["used"] = json!(time());
    write(folder.path(), &entry);
    player.choose_second(Some(3));
    let entry = on_disk(folder.path());
    assert_eq!(
        (&entry["delay"], &entry["delayOf"]),
        (&json!(0.0), &json!("s:7:rus:0"))
    );
    player.rests();
    let mut player = Player::film_of(folder.path());
    player.choose_second(None);
    for (id, wanted) in [(2, 3.0), (3, 0.0)] {
        player.choose(Some(id));
        assert_eq!(player.now.delay, wanted, "{id}");
    }
}

#[test]
fn an_away_second_subtitle_choice_updates_the_legacy_delay_owner() {
    for (second, legacy_owner) in [(Some(3), json!("s:7:rus:0")), (None, Value::Null)] {
        let folder = tempfile::tempdir().unwrap();
        let mut player = Player::film_of(folder.path());
        player.choose(None);
        player.choose_second(Some(2));
        player.set_delay(1.0);
        player.rests();
        let before = on_disk(folder.path());
        assert_eq!(before["delay"], 1.0);
        assert_eq!(before["delayOf"], "s:4:heb:0");

        let mut last = player.now.clone();
        player
            .memory
            .asked_away(&Request::Second(second), &mut last);
        let after = on_disk(folder.path());
        assert_eq!(
            (&after["delay"], &after["delayOf"]),
            (&json!(0.0), &legacy_owner)
        );
        assert_eq!(after["delays"], before["delays"]);
    }
}

fn an_away_pair_keeps_the_new_second_delay(first: Option<i64>, requests: [Request; 2]) {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(Some(3));
    player.set_delay(2.0);
    player.rests();
    player.choose(None);
    player.choose_second(Some(2));
    player.set_delay(1.0);
    player.rests();
    if first.is_some() {
        player.choose(first);
    }

    let mut last = player.now.clone();
    assert_eq!(player.both(), (first, Some(2)));
    for request in requests {
        player.memory.asked_away(&request, &mut last);
    }
    let entry = on_disk(folder.path());
    assert_eq!(
        (&entry["delay"], &entry["delayOf"]),
        (&json!(2.0), &json!("s:7:rus:0"))
    );
}

#[test]
fn away_first_off_then_second_switch_keeps_the_new_second_delay() {
    an_away_pair_keeps_the_new_second_delay(
        Some(1),
        [Request::Track(None), Request::Second(Some(3))],
    );
}

#[test]
fn away_second_switch_then_first_off_keeps_the_new_second_delay() {
    an_away_pair_keeps_the_new_second_delay(None, [Request::Second(Some(3)), Request::Track(None)]);
}

/// The numbers that a shell tells, one after the other, for a track and for none.
#[test]
fn a_delay_after_the_choice_is_kept_and_the_engine_is_told_nothing_more() {
    for choice in [Some(3), None] {
        let folder = tempfile::tempdir().unwrap();
        let mut player = Player::film_of(folder.path());
        player.now.selected = choice;
        (player.now.delay, player.now.asked_delay) = (0.0, 0.0);
        let told = player.memory.asked(Request::Track(choice), &player.now);
        assert_eq!(told, [], "{choice:?}");
        (player.now.delay, player.now.asked_delay) = (-2.0, -2.0);
        assert_eq!(player.memory.asked(Request::Delay, &player.now), []);
        for _ in 0..3 {
            assert_eq!(player.memory.observe(&player.now), [], "{choice:?}");
        }
        assert_eq!(player.kept_delay("film"), Some(-2.0), "{choice:?}");
        player.next("next", &["fra"]);
        assert_eq!(player.now.delay, 0.0, "{choice:?}");
        assert_eq!(player.kept_delay("next"), None);
    }
}

/// The engine has not answered when the next episode opens, which has the same numbers.
#[test]
fn a_second_subtitle_that_was_asked_for_is_not_that_of_the_next_film() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(None);
    player.at_once = false;
    player.choose_second(Some(3));
    player.waiting.clear();
    player.at_once = true;
    player.film("next");
    player.open(&["fra"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.now.selected = None;
    player.now.other = Some(2);
    player.now.asked_delay = -2.0;
    player.now.delay = -2.0;
    player.memory.asked(Request::Delay, &player.now);
    player.rests();
    let kept = player.memory.choices.choice("next").unwrap();
    let kept: Vec<_> = kept.delays.unwrap().into_iter().collect();
    assert_eq!(kept, [("s:4:heb:0".to_owned(), -2.0)]);
}

/// The engine still tells of the one before, twice.
#[test]
fn a_step_right_after_another_second_subtitle_is_of_that_one() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::film_of(folder.path());
    player.choose(None);
    player.choose_second(Some(2));
    player.set_delay(1.0);
    player.at_once = false;
    player.choose_second(Some(3));
    assert_eq!(player.now.asked_delay, 0.0, "it begins with its own");
    player.set_delay(-2.0);
    player.look();
    assert_eq!(player.now.other, Some(2), "nothing was told yet");
    player.answer();
    player.look();
    player.answer();
    assert_eq!((player.both(), player.now.delay), ((None, Some(3)), -2.0));
    player.rests();
    player.at_once = true;
    let mut player = Player::film_of(folder.path());
    for (id, wanted) in [(2, 1.0), (3, -2.0)] {
        player.choose_second(None);
        player.choose(Some(id));
        assert_eq!(player.now.delay, wanted, "{id}");
    }
}

/// The first player has read the entry and is about to give the delay to its subtitle.
#[test]
fn what_an_older_player_left_does_not_come_back_after_a_clear() {
    for cleared in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let russian = json!({"sidecar":{"index":7,"language":"rus"}});
        write(
            folder.path(),
            &json!({"used":1.5,"pick":russian,"delay":-2.0}),
        );
        let mut other = Player::of(folder.path(), "");
        if cleared {
            AFTER_READ.set(Some(Box::new(move || other.clear())));
        }
        let mut player = Player::film_of(folder.path());
        if !cleared {
            assert_eq!((player.on(), player.now.delay), (Some(3), -2.0));
        }
        player.rests();
        player.memory.settle(Some(&player.now));
        let file = folder.path().join("jellyfin-subtitles.json");
        assert_eq!(file.exists(), !cleared);
        if !cleared {
            assert_eq!(on_disk(folder.path())["delays"], json!({"s:7:rus:0": -2.0}));
        }
    }
}

/// One more of a language and a kind: which of them is which is not known any more.
#[test]
fn a_twin_that_is_added_resets_its_kind_and_nothing_else() {
    let (one, two, three) = ((8, "eng"), (9, "eng"), (10, "eng"));
    let server = |more: &[(i32, &str)]| {
        let mut all = vec![listed(HEBREW, 0), listed(RUSSIAN, 1), listed(one, 0)];
        all.extend(more.iter().map(|it| listed(*it, 0)));
        all
    };
    let folder = tempfile::tempdir().unwrap();
    let mine = folder.path().join("mine.srt");
    std::fs::write(&mine, "mine").unwrap();
    let mine = mine.to_str().unwrap();
    let opens = |more: &[(i32, &str)]| {
        let mut player = Player::of(folder.path(), "");
        player.server = server(more);
        player.open(&["eng"]);
        player.arrive_all(&[HEBREW, RUSSIAN, one]);
        player.arrive_all(more);
        player
    };
    let has = |player: &mut Player, wanted: &[f64]| {
        for (id, wanted) in (1..).zip(wanted) {
            player.choose(Some(id));
            assert_eq!(player.now.delay, *wanted, "{id}");
        }
    };
    let mut player = opens(&[two]);
    for (id, delay) in (1..).zip([0.1, 0.2, 0.3, 0.4, 0.5]) {
        player.choose(Some(id));
        player.set_delay(delay);
        player.rests();
    }
    player.add_file(mine);
    player.set_delay(0.6);
    player.rests();
    let mut player = opens(&[two]);
    has(&mut player, &[0.1, 0.2, 0.3, 0.4, 0.5]);

    let mut player = opens(&[two, three]);
    has(&mut player, &[0.1, 0.2, 0.3, 0.0, 0.0, 0.0]);
    player.add_file(mine);
    assert_eq!(player.now.delay, 0.6);
    player.choose(Some(5));
    player.set_delay(0.7);
    player.rests();
    let mut player = opens(&[two, three]);
    has(&mut player, &[0.1, 0.2, 0.3, 0.0, 0.7, 0.0]);
}

/// Of these fields a player from before #1880 needs the first two, and it reads no others.
#[test]
fn an_older_player_reads_an_entry_with_zeros_as_ever() {
    #[derive(serde::Deserialize)]
    struct Before {
        used: f64,
        delay: f64,
        pick: Value,
        rank: Option<u8>,
        second: Option<Value>,
    }
    let folder = tempfile::tempdir().unwrap();
    let twins = [(8, "eng"), (9, "eng")];
    let mut player = Player::of(folder.path(), "");
    player.server = twins.map(|it| listed(it, 0)).to_vec();
    player.open(&[]);
    player.arrive_all(&twins);
    player.choose(Some(1));
    player.set_delay(-2.0);
    player.rests();
    let entry = on_disk(folder.path());
    let delays = json!({"s:8:eng:0": -2.0, "s:9:eng:0": 0.0});
    assert_eq!(entry["delays"], delays);
    let before: Before = serde_json::from_value(entry).unwrap();
    assert!(before.used > 0.0);
    assert_eq!(before.delay, -2.0);
    assert_eq!(before.pick, json!({"sidecar":{"index":8,"language":"eng"}}));
    assert_eq!((before.rank, before.second), (None, None));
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
