//! The neighbours of an episode that plays on an Apple TV, and the button over its titles (#2052, #2053).
use super::home::episode;
use super::*;
use crate::playing_tracks::TrackId;

const SHOW: u128 = 300;
const FIRST: u128 = 61;
const SECOND: u128 = 62;
const THIRD: u128 = 63;
const SPECIAL: u128 = 60;
const ALIEN: u128 = 71;

/// As the server pages the episodes of one show.
pub(super) fn of_show(line: &str, titles: &[Value]) -> Vec<Value> {
    let show = line.split("/Shows/").nth(1).unwrap();
    let start = line.split("startIndex=").nth(1).unwrap();
    let start: usize = start.split(['&', ' ']).next().unwrap().parse().unwrap();
    let rows = titles.iter().filter(|row| row["SeriesId"] == show[..32]);
    rows.skip(start).take(200).cloned().collect()
}

fn in_season(mut episode: Value, season: u32) -> Value {
    episode["ParentIndexNumber"] = season.into();
    episode
}

/// A special, two seasons, an episode of another show, and a film.
fn titles_there() -> Vec<Value> {
    vec![
        row(1, FILM, "Low Tide", "Movie"),
        in_season(episode(SPECIAL, SHOW, 1, "Extra"), 0),
        episode(FIRST, SHOW, 1, "One"),
        episode(SECOND, SHOW, 2, "Two"),
        in_season(episode(THIRD, SHOW, 1, "Three"), 2),
        episode(ALIEN, 301, 1, "Elsewhere"),
    ]
}

fn remote(server: &Server) -> Remote {
    let remote = Remote::new(server, &[], false);
    let mut features = remote.player.shell.features.lock().unwrap();
    (features.episodes, features.skip_intro) = (true, true);
    drop(features);
    remote
}

impl Remote {
    /// The Apple TV says that this plays.
    fn shell_plays(&self, item: u128) {
        let mut state = self.player.shell.state.lock().unwrap();
        state.status = PlaybackStatus::Playing;
        state.item = Some(hex(item));
        state.source += 1;
    }

    fn state(&self) -> Value {
        self.player.get("/v1/state", &self.token).json()
    }

    /// Once the library has answered. The phone asks again and again, as it does.
    fn settled(&self, server: &Server, item: u128) -> Value {
        self.shell_plays(item);
        let asked = || {
            let asked = server.asked();
            let question = format!("/Items/{} ", hex(item));
            asked.iter().any(|line| line.contains(&question))
        };
        for _ in 0..400 {
            let state = self.state();
            if !state["episodes"].is_null() {
                return state;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(asked(), "the library was asked about it");
        self.state()
    }

    fn steps(&self, action: &str) -> Option<String> {
        self.steps_from(action, None)
    }

    /// `shown`: the episode on the screen of the phone.
    fn steps_from(&self, action: &str, shown: Option<u128>) -> Option<String> {
        let shown = shown.map(|item| format!("jellyfin.video.{}", hex(item)));
        self.commands(&json!({"id":Uuid::new_v4(),"action":action,"from":shown}));
        let plays = std::mem::take(&mut *self.player.shell.plays.lock().unwrap());
        let play = plays.into_iter().next()?;
        assert!(play.resume, "it goes on where it was left");
        match play.media {
            PlayMedia::Jellyfin { item, .. } => Some(item),
            PlayMedia::Youtube { .. } => None,
        }
    }

    fn commands(&self, body: &Value) -> Answer {
        self.player.post("/v1/command", &self.token, body)
    }
}

fn can(state: &Value) -> (bool, bool) {
    let can = &state["can"];
    (can["previous"] == true, can["next"] == true)
}

#[test]
fn a_phone_steps_through_a_show_that_it_has_never_listed() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    // It was begun on the television itself.
    assert_eq!(can(&remote.settled(&server, FIRST)), (false, true));
    assert_eq!(remote.steps("previous"), None, "it is the first one");
    assert_eq!(remote.steps("next"), Some(hex(SECOND)));
    assert_eq!(can(&remote.settled(&server, SECOND)), (true, true));
    assert_eq!(remote.steps("previous"), Some(hex(FIRST)));
    remote.settled(&server, SECOND);
    assert_eq!(remote.steps("next"), Some(hex(THIRD)), "the next season");
    assert_eq!(can(&remote.settled(&server, THIRD)), (true, false));
    assert_eq!(remote.steps("next"), None, "it is the last one");
    assert_eq!(remote.steps("previous"), Some(hex(SECOND)));
    // The shell hears of a choice, never of a step that it could not take.
    assert!(remote.player.shell.commands.lock().unwrap().is_empty());
    let lists = server.asked();
    let lists = lists.iter().filter(|line| line.contains("/Episodes"));
    assert_eq!(lists.count(), 1, "one list serves the whole show");
}

/// Each way with where it begins, and what comes after the second episode.
const WAYS: [(&str, u128, u128); 2] = [("next", FIRST, THIRD), ("previous", THIRD, FIRST)];

#[test]
fn a_second_tap_while_an_episode_opens_does_not_jump_over_it() {
    for (action, start, beyond) in WAYS {
        let server = Server::start(films(), titles_there());
        let remote = remote(&server);
        remote.settled(&server, start);
        assert_eq!(remote.steps(action), Some(hex(SECOND)));
        assert_eq!(
            remote.steps(action),
            None,
            "the player has not named it yet"
        );
        remote.shell_plays(SECOND);
        remote.player.shell.state.lock().unwrap().status = PlaybackStatus::Opening;
        for _ in 0..2 {
            assert_eq!(remote.steps(action), None, "it has, and it opens");
            assert_eq!(can(&remote.state()), (false, false));
        }
        remote.player.shell.state.lock().unwrap().status = PlaybackStatus::Playing;
        assert_eq!(can(&remote.state()), (true, true));
        assert_eq!(
            remote.steps(action),
            Some(hex(beyond)),
            "one after the other"
        );
    }
}

#[test]
fn a_tap_on_a_screen_that_shows_the_episode_before_does_nothing() {
    for (action, start, beyond) in WAYS {
        let server = Server::start(films(), titles_there());
        let remote = remote(&server);
        remote.settled(&server, start);
        assert_eq!(remote.steps_from(action, Some(start)), Some(hex(SECOND)));
        remote.settled(&server, SECOND);
        assert_eq!(remote.steps_from(action, Some(start)), None);
        let after = remote.steps_from(action, Some(SECOND));
        assert_eq!(after, Some(hex(beyond)), "the screen has followed");
    }
}

#[test]
fn two_phones_at_once_take_one_step() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    remote.settled(&server, FIRST);
    std::thread::scope(|scope| {
        for id in ["one", "two"] {
            let tap = json!({"id":id,"action":"next"});
            let remote = &remote;
            scope.spawn(move || assert_eq!(remote.commands(&tap).status, 200));
        }
    });
    assert_eq!(remote.player.shell.plays.lock().unwrap().len(), 1);
}

#[test]
fn the_same_tap_sent_twice_is_one_step() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    remote.settled(&server, FIRST);
    let tap = json!({"id":"one","action":"next"});
    let first = remote.commands(&tap).json();
    assert_eq!(first["status"], "opening");
    assert_eq!(first["item"]["title"], "Two");
    assert_eq!(can(&first), (false, false));
    assert!(first["episodes"].is_null(), "{first}");
    remote.commands(&tap);
    assert_eq!(remote.player.shell.plays.lock().unwrap().len(), 1);
    // The reply was lost, and the phone sends it again when the episode plays already.
    remote.settled(&server, SECOND);
    remote.commands(&tap);
    assert_eq!(remote.player.shell.plays.lock().unwrap().len(), 1);
}

#[test]
fn every_episode_can_be_chosen_and_the_list_says_which_one_plays() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    let state = remote.settled(&server, SECOND);
    let current = format!("jellyfin.video.{}", hex(SECOND));
    assert_eq!(state["episodes"]["current"], current);
    let node = state["episodes"]["node"].as_str().unwrap();
    let list = remote
        .player
        .get(&format!("/v1/browse?node={node}"), &remote.token);
    let list = list.json();
    assert_eq!(list["title"], "Show 300");
    assert_eq!(titles(&list), ["Extra", "One", "Two", "Three"]);
    let seasons = list["items"].as_array().unwrap().iter();
    let seasons: Vec<_> = seasons.map(|item| item["season"].as_u64()).collect();
    assert_eq!(seasons, [Some(0), Some(1), Some(1), Some(2)]);
    assert!(remote.plays(THIRD) && remote.plays(SPECIAL));
}

#[test]
fn a_film_has_no_neighbours_and_is_asked_about_once() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    remote.shell_plays(FILM);
    remote.player.shell.state.lock().unwrap().status = PlaybackStatus::Opening;
    remote.state();
    std::thread::sleep(Duration::from_millis(50));
    let question = format!("/Items/{} ", hex(FILM));
    let asked = || {
        let asked = server.asked();
        asked.iter().filter(|line| line.contains(&question)).count()
    };
    assert_eq!(asked(), 0, "a film that opens needs the library itself");
    remote.player.shell.state.lock().unwrap().status = PlaybackStatus::Playing;
    for _ in 0..40 {
        let state = remote.state();
        assert_eq!(can(&state), (false, false));
        assert!(state.get("episodes").is_none(), "{state}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(asked(), 1);
    assert_eq!(
        (remote.steps("next"), remote.steps("previous")),
        (None, None)
    );
}

#[test]
fn a_server_that_is_busy_is_asked_again_after_a_while() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    server.busy.lock().unwrap().push("/Episodes".into());
    remote.shell_plays(FIRST);
    let lists = || {
        let asked = server.asked();
        asked
            .iter()
            .filter(|line| line.contains("/Episodes"))
            .count()
    };
    // The thread that asks has time to come back and ask again, if it would.
    let asks = || {
        for _ in 0..40 {
            assert_eq!(can(&remote.state()), (false, false));
            std::thread::sleep(Duration::from_millis(5));
        }
        lists()
    };
    let failed = asks();
    assert!(failed > 0);
    assert_eq!(asks(), failed, "not with every question of the phone");
    remote.player.at(9);
    assert_eq!(asks(), failed, "nor before the pause is over");
    server.busy.lock().unwrap().clear();
    remote.player.at(11);
    assert_eq!(can(&remote.settled(&server, FIRST)), (false, true));
}

#[test]
fn an_episode_of_a_hidden_library_is_neither_named_nor_reached() {
    let mut there = titles_there();
    // The server gathers the show from two libraries.
    // Nobody asks about the second one, and what lies beside it says nothing for it. Both are in
    // a folder of the library, so they do not name the hidden library themselves.
    let folder = 80;
    there.push(row(4, folder, "Season 2", "Season"));
    for (number, name) in [(1, "Hidden"), (2, "Hidden too")] {
        let item = THIRD + u128::from(number);
        let mut hidden = in_season(episode(item, SHOW, number + 1, name), 2);
        hidden["ParentId"] = hex(folder).into();
        there.push(hidden);
    }
    let mut libraries = films();
    libraries.push(root(4, "Other shows", "tvshows"));
    let server = Server::start(libraries, there);
    let remote = remote(&server);
    remote.shows(&[4], false);
    let state = remote.settled(&server, THIRD);
    assert_eq!(can(&state), (true, false));
    let node = state["episodes"]["node"].as_str().unwrap();
    let list = remote
        .player
        .get(&format!("/v1/browse?node={node}"), &remote.token);
    assert_eq!(titles(&list.json()), ["Extra", "One", "Two", "Three"]);
    for hidden in [THIRD + 1, THIRD + 2] {
        assert!(!remote.plays(hidden));
    }
}

#[test]
fn a_player_from_before_keeps_its_own_steps() {
    let server = Server::start(films(), titles_there());
    let remote = Remote::new(&server, &[], false);
    remote.shell_plays(FIRST);
    remote.player.shell.state.lock().unwrap().can_next = true;
    let state = remote.state();
    assert_eq!(can(&state), (false, true));
    assert!(state.get("episodes").is_none() && state.get("skip_intro").is_none());
    remote.commands(&json!({"id":"n","action":"next"}));
    let commands = remote.player.shell.commands.lock().unwrap().clone();
    assert_eq!(commands, [Command::Next]);
    let info = remote.player.get("/v1/info", &remote.token).json();
    for new in ["episodes", "skip_intro"] {
        assert!(
            !info["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(new))
        );
    }
}

#[test]
fn the_button_over_the_titles_is_pressed_only_while_it_is_there() {
    let server = Server::start(films(), titles_there());
    let remote = remote(&server);
    let (one, other) = (TrackId::of("one", ""), TrackId::of("other", ""));
    let shows = |button: Option<TrackId>, status: PlaybackStatus| {
        let mut state = remote.player.shell.state.lock().unwrap();
        (state.skip_intro, state.status) = (button, status);
    };
    let press = |button: TrackId| {
        let body = json!({"id":Uuid::new_v4(),"action":"skip_intro","value":button});
        assert_eq!(remote.commands(&body).status, 200);
        std::mem::take(&mut *remote.player.shell.commands.lock().unwrap())
    };
    remote.shell_plays(FIRST);
    assert!(remote.state().get("skip_intro").is_none());
    assert!(press(one).is_empty(), "it is not there yet");
    shows(Some(one), PlaybackStatus::Playing);
    assert_eq!(remote.state()["skip_intro"], json!(one));
    assert!(press(other).is_empty(), "that one was of another episode");
    assert_eq!(press(one), [Command::SkipIntro(one)]);
    shows(None, PlaybackStatus::Playing);
    assert!(press(one).is_empty(), "it has gone");
    shows(Some(one), PlaybackStatus::Opening);
    assert!(remote.state().get("skip_intro").is_none());
    assert!(press(one).is_empty());
    for wrong in [json!(3), json!("x"), Value::Null] {
        let body = json!({"id":Uuid::new_v4(),"action":"skip_intro","value":wrong});
        assert_eq!(remote.commands(&body).status, 400);
    }
}
