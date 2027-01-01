//! #1829: the second subtitle of a film comes back as the first one does.

use super::*;
use serde_json::Value;

const ENGLISH: (i32, &str) = (9, "eng");

impl Player {
    /// A player of its own, which keeps the choices in `folder`.
    pub(super) fn of(folder: &std::path::Path, preferred: &str) -> Self {
        let mut player = Self::new(preferred);
        let choices = SubtitleChoices::at(folder.join("jellyfin-subtitles.json"));
        player.memory = SubtitleMemory::new(choices);
        player
    }

    pub(super) fn choose_second(&mut self, id: Option<i64>) {
        self.ask(Request::Second(id), Action::Second(id));
    }

    pub(super) fn both(&self) -> (Option<i64>, Option<i64>) {
        (self.now.selected, self.now.other)
    }

    fn kept_second(&self, film: &str) -> Option<Pick> {
        self.memory.choices.choice(film)?.second
    }

    pub(super) fn arrive_all(&mut self, files: &[(i32, &str)]) {
        for file in files {
            self.arrive(*file);
        }
    }

    /// Nothing was asked of the first subtitle.
    fn first_was_left_alone(&self) {
        let touches = |it: &Action| matches!(it, Action::Select(_) | Action::Restore(_));
        assert!(!self.sent.iter().any(touches), "{:?}", self.sent);
    }
}

#[test]
fn both_subtitles_come_back_after_a_new_start() {
    let folder = tempfile::tempdir().unwrap();
    // A file of the server, a track inside the film, and Off.
    for (id, kept) in [
        (Some(3), sidecar(HEBREW)),
        (Some(1), embedded(1, "eng")),
        (None, Some(Pick::Off)),
    ] {
        let mut player = Player::of(folder.path(), "");
        player.open(&["eng", "fra"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        player.choose(Some(4));
        player.choose_second(id);
        assert_eq!(player.both(), (Some(4), id));
        assert_eq!(player.kept_second("film"), kept);
        assert_eq!(player.kept("film"), sidecar(RUSSIAN), "it stays beside it");

        let mut player = Player::of(folder.path(), "");
        player.open(&["eng", "fra"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        assert_eq!(player.both(), (Some(4), id), "{kept:?}");
    }
}

#[test]
fn only_the_viewer_turns_a_second_subtitle_on() {
    let mut player = Player::new("ru,rus");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(3), None), "Settings are for the first");
    assert_eq!(player.memory.choices.choice("film"), None);
    // The first one is off, and the second one stays.
    player.choose_second(Some(2));
    player.choose(None);
    assert_eq!(player.both(), (None, Some(2)));
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (None, Some(2)));
    // The other film knows of none.
    player.film("another");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(3), None));
}

#[test]
fn a_second_file_that_is_still_to_come_waits_and_gives_way_to_the_viewer() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose_second(Some(3));
    player.open(&["eng"]);
    player.arrive(HEBREW);
    assert_eq!(player.both(), (Some(1), None), "it is on its way");
    player.choose_second(Some(2));
    player.arrive(RUSSIAN);
    assert_eq!(player.both(), (Some(1), Some(2)));
    assert_eq!(player.kept_second("film"), sidecar(HEBREW));
}

#[test]
fn a_second_file_with_another_number_is_found_by_its_language_and_one_that_is_gone_is_not_replaced()
{
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose_second(Some(3));
    let moved = (12, "rus");
    player.server = vec![listed(HEBREW, 0), listed(moved, 0)];
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, moved]);
    assert_eq!(player.both(), (Some(1), Some(3)));
    player.first_was_left_alone();

    player.server = vec![listed(HEBREW, 0)];
    player.open(&["eng"]);
    player.arrive(HEBREW);
    assert_eq!(player.both(), (Some(1), None));
    player.first_was_left_alone();
    assert_eq!(player.kept_second("film"), sidecar(RUSSIAN), "for later");
}

/// The file of the second one cannot be read, and comes only when it is asked for again.
#[test]
fn a_second_file_that_is_late_does_not_touch_the_first() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose(Some(2));
    player.choose_second(Some(3));
    player.open(&["eng"]);
    player.arrive(HEBREW);
    assert_eq!(player.both(), (Some(2), None));
    player.sent.clear();
    player.fail(&[RUSSIAN.0]);
    for _ in 0..5 {
        player.look();
    }
    assert_eq!(player.sent, [], "nothing flickers");
    player.fail(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.sent, [Action::Second(Some(3))], "once");
    assert_eq!(player.both(), (Some(2), Some(3)));
}

#[test]
fn a_track_that_is_first_becomes_the_second_only_when_it_is_free() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose(Some(3));
    player.choose_second(Some(1));
    // The engine begins with it as the first one, and the first is still on its way.
    player.open(&["eng"]);
    player.arrive(HEBREW);
    assert_eq!(player.both(), (Some(1), None));
    assert_eq!(player.sent, [], "the engine would not do it");
    player.arrive(RUSSIAN);
    assert_eq!(player.both(), (Some(3), Some(1)));

    // Its file is gone, and the track inside is all that there is: it stays the second one.
    player.server = vec![listed(HEBREW, 0)];
    player.open(&["eng"]);
    player.arrive(HEBREW);
    assert_eq!(player.both(), (None, Some(1)));
}

fn episode_before(preferred: &str) -> Player {
    let mut player = Player::new(preferred);
    player.server.push(listed(ENGLISH, 0));
    player.open(&[]);
    player.arrive_all(&[HEBREW, RUSSIAN, ENGLISH]);
    player.choose(Some(2));
    player.choose_second(Some(3));
    player
}

#[test]
fn the_next_episode_takes_both_languages_over() {
    let mut player = episode_before("");
    let (english, russian) = ((1, "en"), (2, "ru"));
    player.server = vec![listed(english, 0), listed(russian, 0)];
    player.next("next", &["fra"]);
    player.arrive_all(&[english, russian]);
    assert_eq!(player.both(), (Some(3), Some(2)));
    assert_eq!(player.memory.choices.choice("next"), None, "nobody chose");

    player.choose_second(None);
    player.next("third", &["fra"]);
    player.arrive_all(&[english, russian]);
    assert_eq!(player.both(), (Some(3), None), "Off goes along too");

    // A film that the viewer opens takes nothing.
    let mut player = episode_before("");
    player.film("another");
    player.memory.breaks_off();
    player.open(&["fra"]);
    player.arrive_all(&[HEBREW, RUSSIAN, ENGLISH]);
    assert_eq!(player.both(), (Some(1), None));
}

#[test]
fn a_film_opened_by_hand_that_never_loads_hands_on_no_second_one() {
    let mut player = episode_before("");
    player.memory.breaks_off();
    // The row behind it opens, and the last film that played is still the one before.
    player.next("next", &["fra"]);
    player.arrive_all(&[HEBREW, RUSSIAN, ENGLISH]);
    assert_eq!(player.both(), (Some(1), None));
}

#[test]
fn an_episode_that_has_only_the_second_language_shows_it_in_its_place() {
    // The film turns its own English track on, as the first one.
    for (preferred, both) in [
        ("", (None, Some(1))),
        ("de,deu", (None, Some(1))),
        // Settings want it there.
        ("en,eng", (Some(1), None)),
    ] {
        let mut player = episode_before(preferred);
        player.server = vec![listed(HEBREW, 0)];
        player.next("next", &["eng"]);
        player.arrive(HEBREW);
        assert_eq!(player.both(), both, "{preferred}");
        player.look();
        assert_eq!(player.both(), both, "{preferred}");
    }
    // As a file of the server it has never been the first.
    let mut player = episode_before("");
    player.server = vec![listed(ENGLISH, 0)];
    player.next("next", &["fra"]);
    player.arrive(ENGLISH);
    assert_eq!(player.both(), (Some(1), Some(2)));
    player.first_was_left_alone();
}

/// The page of the film and the queue of the engine tell of the first one only.
#[test]
fn a_choice_on_the_page_and_a_track_along_the_queue_leave_the_second_one_alone() {
    let mut player = Player::new("");
    player.open(&["eng", "rus", "fra"]);
    player.choose(Some(2));
    player.choose_second(Some(1));
    player.page(&["eng", "rus", "fra"], Chosen::Track(3));
    player.now.selected = Some(3); // the engine has opened the film with it
    player.look();
    assert_eq!(player.both(), (Some(3), Some(1)));
    assert_eq!(player.kept_second("film"), embedded(1, "eng"));

    let mut player = episode_before("");
    player.now.carried = true;
    player.next("next", &["fra"]);
    player.arrive_all(&[HEBREW, RUSSIAN, ENGLISH]);
    assert_eq!(player.both(), (Some(1), Some(4)));
}

#[test]
fn the_kind_of_the_second_one_goes_along() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::of(folder.path(), "");
    let (full, forced) = ((1, "rus"), (2, "rus"));
    player.server = vec![listed(full, 0), listed(forced, 2)];
    player.open(&["eng"]);
    player.arrive_all(&[full, forced]);
    player.choose_second(Some(3));
    let kept = player.memory.choices.choice("film").unwrap();
    assert_eq!((kept.second_rank, kept.rank), (2, 0));
    let anew = Player::of(folder.path(), "");
    assert_eq!(anew.memory.choices.choice("film"), Some(kept));
    player.next("next", &["eng"]);
    player.arrive_all(&[full, forced]);
    assert_eq!(player.both(), (Some(1), Some(3)));
}

#[test]
fn a_private_session_writes_nothing_of_the_second_one_and_keeps_it_when_the_film_loads_again() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose_second(Some(3));

    // Opened in one it takes nothing, and what is chosen there is not written down.
    player.private_session();
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), None));
    player.choose_second(Some(2));
    assert_eq!(player.kept_second("film"), sidecar(RUSSIAN));
    player.load_again_with(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), Some(2)), "the choice of now");

    // It came on by itself, and the session began later.
    player.private_session_ends();
    player.film("film");
    player.now.again = false;
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), Some(3)));
    player.private_session();
    player.load_again_with(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), Some(3)));
}

#[test]
fn a_file_that_the_viewer_added_as_the_second_one_is_not_kept_as_the_first_is_not() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    let mine = player.add(MINE, None);
    player.choose_second(Some(mine));
    assert_eq!(player.both(), (Some(1), Some(mine)));
    assert_eq!(player.memory.choices.choice("film"), None);
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), None), "nothing takes its place");
    player.add_file(MINE);
    assert_eq!(player.memory.choices.choice("film"), None);
}

#[test]
fn a_cleared_history_takes_the_second_one_along() {
    let folder = tempfile::tempdir().unwrap();
    let mut player = Player::of(folder.path(), "");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    player.choose_second(Some(3));
    player.clear();
    assert_eq!(player.kept_second("film"), None);
    player.choose_second(Some(2));
    assert_eq!(player.kept_second("film"), None, "until it is opened anew");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!(player.both(), (Some(1), None));
}

#[test]
fn a_choice_of_the_second_one_right_before_the_film_goes_is_kept() {
    let mut player = Player::new("");
    player.open(&["eng", "rus"]);
    player.at_once = false;
    player.choose_second(Some(2));
    assert!(player.memory.waits());
    assert_eq!(player.kept_second("film"), None);
    let mut now = player.now.clone();
    now.other = Some(2);
    player.memory.settle(Some(&now));
    assert_eq!(player.kept_second("film"), embedded(2, "rus"));
    assert_eq!(player.kept("film"), None);
}

/// An entry of before has no second subtitle, and neither the first one nor the delay is changed.
#[test]
fn an_entry_without_a_second_one_is_read_and_gets_one() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("jellyfin-subtitles.json");
    let before = r#"{"film":{"used":1.5,"pick":{"sidecar":{"index":7,"language":"rus"}},"rank":1,"delay":-2.4,"newer":[1]}}"#;
    std::fs::write(&file, before).unwrap();
    let mut player = Player::of(folder.path(), "");
    player.open(&["eng"]);
    player.arrive_all(&[HEBREW, RUSSIAN]);
    assert_eq!((player.both(), player.now.delay), ((Some(3), None), -2.4));
    let delays = player
        .sent
        .iter()
        .filter(|it| matches!(it, Action::Delay(_)));
    assert_eq!(delays.count(), 1, "there is one for both");
    player.choose_second(Some(2));
    let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let entry = &on_disk["film"];
    let second = json!({"sidecar":{"index":4,"language":"heb"}});
    let first = json!({"sidecar":{"index":7,"language":"rus"}});
    assert_eq!((&entry["pick"], &entry["second"]), (&first, &second));
    assert_eq!((&entry["rank"], &entry["delay"]), (&json!(1), &json!(-2.4)));
    assert_eq!(entry["newer"], json!([1]));
    assert!(
        entry.get("secondRank").is_none(),
        "the full text goes without"
    );
}

/// #1809: a shell can ask before the engine has loaded anything.
#[test]
fn what_is_kept_is_known_without_an_engine() {
    let mut player = Player::new("");
    player.open(&["eng", "rus", "fra"]);
    player.arrive(HEBREW);
    player.choose(Some(2));
    player.choose_second(Some(3));
    let memory = &player.memory;
    assert_eq!(memory.remembered(&Film::Nobody), None);
    assert_eq!(memory.remembered(&Film::Unknown), None);
    let kept = memory.remembered(&known("film")).unwrap();
    let tracks = &player.now.tracks;
    assert_eq!(kept.inside(tracks), [Some(Some(2)), Some(Some(3))]);
    assert_eq!(
        kept.inside(&tracks[..2]),
        [Some(Some(2)), None],
        "it is gone"
    );
    player.choose(None);
    player.choose_second(Some(4));
    let kept = player.memory.remembered(&known("film")).unwrap();
    assert_eq!(kept.inside(&player.now.tracks), [Some(None), None]);
    let one = Choice {
        pick: embedded(2, "rus"),
        second: embedded(2, "rus"),
        ..Choice::default()
    };
    assert_eq!(
        one.inside(&player.now.tracks),
        [Some(Some(2)), None],
        "never both"
    );
}

/// The film has its own English track on as the first one, which is what the second waits for.
#[test]
fn off_does_not_bring_the_same_text_back_as_the_second_one() {
    let waits_in_the_next_episode = || {
        let mut player = episode_before("en,eng");
        player.server = vec![listed(HEBREW, 0)];
        player.next("next", &["eng"]);
        player.arrive(HEBREW);
        player
    };
    let waits_for_the_first_file = || {
        let mut player = Player::new("");
        player.open(&["eng"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        player.choose(Some(3));
        player.choose_second(Some(1));
        player.open(&["eng"]);
        player.arrive(HEBREW);
        player
    };
    for waits in [
        &waits_in_the_next_episode as &dyn Fn() -> Player,
        &waits_for_the_first_file,
    ] {
        for first in [None, Some(2)] {
            let mut player = waits();
            assert_eq!(player.both(), (Some(1), None));
            player.choose(first);
            player.look();
            assert_eq!(player.both(), (first, None));
            // Neither when the film loads again, nor in the next episode.
            player.load_again_with(&[HEBREW]);
            assert_eq!(player.both(), (first, None));
            player.now.again = false;
            player.next("third", &["eng"]);
            player.arrive(HEBREW);
            assert_eq!(player.both().1, None);
        }
    }
    // A delay is no choice of a text, and the viewer can still turn it on.
    let mut player = waits_for_the_first_file();
    player.set_delay(0.5);
    player.arrive(RUSSIAN);
    assert_eq!(player.both(), (Some(3), Some(1)));
    let mut player = waits_for_the_first_file();
    player.choose(None);
    player.choose_second(Some(1));
    player.load_again_with(&[HEBREW]);
    assert_eq!(player.both(), (None, Some(1)));
}

/// The episodes have the same tracks, and the queue knows which one it was.
#[test]
fn the_very_same_track_goes_along_whatever_its_language_says() {
    for (tracks, first, second) in [
        // Two translations in one language, and the other one can be the first subtitle.
        (["eng", "rus", "rus"], 1, 3),
        (["eng", "rus", "rus"], 2, 3),
        (["eng", "und", "und"], 1, 3),
    ] {
        for private in [false, true] {
            let mut player = Player::new("");
            if private {
                player.private_session();
            }
            player.now.carried = true;
            player.now.carried_second = Some(Some(second));
            player.now.selected = None;
            player.open(&tracks);
            player.now.selected = Some(first); // it has come along too
            player.look();
            assert_eq!(player.both(), (Some(first), Some(second)), "{tracks:?}");
            assert_eq!(player.memory.choices.choice("film"), None);
            // Off goes along as well.
            player.now.carried_second = Some(None);
            player.open(&tracks);
            assert_eq!(player.both().1, None);
        }
    }
    // What the film has of its own goes before it, and so does a later choice of the viewer.
    let mut player = Player::new("");
    player.open(&["eng", "rus", "rus"]);
    player.choose_second(Some(2));
    player.now.carried_second = Some(Some(3));
    player.open(&["eng", "rus", "rus"]);
    assert_eq!(player.both(), (Some(1), Some(2)));
    player.film("another");
    player.open(&["eng", "rus", "rus"]);
    assert_eq!(player.both(), (Some(1), Some(3)));
    // Where the tracks are others its language is looked for.
    player.now.carried_second = None;
    player.next("next", &["eng", "rus"]);
    assert_eq!(player.both().1, Some(2));
}

/// The stream broke off, and the viewer chooses on the card, or while the film loads again.
#[test]
fn a_choice_while_the_film_is_away_holds_when_it_is_back() {
    for private in [false, true] {
        let mut player = Player::new("");
        player.open(&["eng"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        player.choose(Some(2));
        player.choose_second(Some(3));
        if private {
            player.private_session();
        }
        let mut last = player.now.clone();
        player.memory.asked_away(&Request::Second(None), &mut last);
        player
            .memory
            .asked_away(&Request::Track(Some(1)), &mut last);
        let kept = [player.kept("film"), player.kept_second("film")];
        let expected = if private {
            [sidecar(HEBREW), sidecar(RUSSIAN)]
        } else {
            [embedded(1, "eng"), Some(Pick::Off)]
        };
        assert_eq!(kept, expected);
        player.load_again_with(&[HEBREW, RUSSIAN]);
        assert_eq!(player.both(), (Some(1), None));

        let mut last = player.now.clone();
        player.memory.asked_away(&Request::Track(None), &mut last);
        player
            .memory
            .asked_away(&Request::Second(Some(2)), &mut last);
        player.load_again_with(&[HEBREW, RUSSIAN]);
        assert_eq!(player.both(), (None, Some(2)));
    }
}

/// The remembered file could not be read, so the second one waits for the track inside that the film has
/// turned on. The file comes after all, but the viewer has pressed Off meanwhile.
#[test]
fn a_late_file_does_not_undo_that_the_second_one_gave_way() {
    for off in [false, true] {
        let mut player = Player::new("");
        player.open(&["rus"]);
        player.arrive_all(&[HEBREW, RUSSIAN]);
        player.choose_second(Some(3));
        player.open(&["rus"]);
        player.arrive(HEBREW);
        player.fail(&[RUSSIAN.0]);
        assert_eq!(player.both(), (Some(1), None));
        if off {
            player.choose(None);
        }
        assert_eq!(player.memory.second_gave_way(), off);
        player.fail(&[]);
        player.arrive(RUSSIAN);
        let both = if off {
            (None, None)
        } else {
            (Some(1), Some(3))
        };
        assert_eq!(player.both(), both);
    }
}
