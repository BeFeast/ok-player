//! The scenarios of `JellyfinSubtitleMemoryTests.swift`, over a player that answers when the test
//! says so.

use super::*;
use serde_json::json;

#[path = "second_subtitle_tests.rs"]
mod second;

#[path = "subtitle_delay_tests.rs"]
mod delays;

const HEBREW: (i32, &str) = (4, "heb");
const RUSSIAN: (i32, &str) = (7, "rus");
const MINE: &str = "/m/mine.srt";

fn sidecar((index, language): (i32, &str)) -> Option<Pick> {
    let language = language.to_owned();
    Some(Pick::Sidecar { index, language })
}

fn embedded(id: i64, language: &str) -> Option<Pick> {
    let language = Some(language.to_owned());
    Some(Pick::Embedded { id, language })
}

fn path((index, language): (i32, &str)) -> String {
    format!("/tmp/{index}.{language}.srt")
}

struct Player {
    memory: SubtitleMemory,
    now: Playing,
    /// The server's own list, in its order.
    server: Vec<Listed>,
    sent: Vec<Action>,
    /// What the engine was told and has not done yet.
    waiting: Vec<Action>,
    at_once: bool,
    opened: u64,
}

fn listed((index, language): (i32, &str), rank: u8) -> Listed {
    let language = language.to_owned();
    Listed {
        index,
        language,
        rank,
    }
}

/// It knows one delay for the film.
fn an_older_player_moves(choices: &mut SubtitleChoices, delay: f64) {
    choices.keep_delays("film", BTreeMap::new(), Some(On::Nothing(delay)), time());
}

fn known(name: &str) -> Film {
    Film::Known(name.to_owned())
}

impl Player {
    fn new(preferred: &str) -> Self {
        Self {
            memory: SubtitleMemory::default(),
            now: Playing {
                location: String::new(),
                opening: 0,
                again: false,
                tracks: vec![],
                selected: None,
                other: None,
                served: vec![],
                waiting: vec![],
                stored_pending: false,
                listing: None,
                loads: Loads::Yes,
                failed: vec![],
                carried: false,
                carried_second: None,
                delay: 0.0,
                asked_delay: 0.0,
                film: known("film"),
                preferred: Some(preferred.to_owned()),
            },
            server: vec![listed(HEBREW, 0), listed(RUSSIAN, 0)],
            sent: vec![],
            waiting: vec![],
            at_once: true,
            opened: 0,
        }
    }

    /// A new address every time. `languages` are the film's own tracks, the first one selected.
    /// `rus!` is a forced one, and `rus~` one for the hard of hearing.
    fn open_with(&mut self, languages: &[&str], listing: Option<Listing>) {
        self.new_address();
        self.load(languages, listing);
    }

    fn new_address(&mut self) {
        self.opened += 1;
        self.now.location = format!("okpjellyfin://{}/Film.mkv", self.opened);
    }

    fn open_in_run(&mut self, run: u64, languages: &[&str], listing: Option<Listing>) {
        self.new_address();
        self.memory.enters_run(run, &self.now);
        self.load(languages, listing);
    }

    fn load(&mut self, languages: &[&str], listing: Option<Listing>) {
        self.sent.clear();
        self.waiting.clear();
        let now = &mut self.now;
        (now.failed, now.served) = (vec![], vec![]);
        (now.delay, now.asked_delay) = (0.0, 0.0);
        now.listing = listing;
        let track = |(id, language): (i64, &&str)| OpenTrack {
            id,
            language: Some(language.trim_end_matches(['!', '~']).to_owned()),
            rank: match language.as_bytes().last() {
                Some(b'!') => 2,
                Some(b'~') => 1,
                _ => 0,
            },
            file: None,
        };
        now.tracks = (1..).zip(languages).map(track).collect();
        now.selected = now.tracks.first().map(|track| track.id);
        now.other = None;
        self.look();
    }

    fn listing(&self) -> Listing {
        Listing {
            tracks: Some(self.server.clone()),
            ..Listing::default()
        }
    }

    fn open(&mut self, languages: &[&str]) {
        let listing = self.listing();
        self.open_with(languages, Some(listing));
    }

    fn page(&mut self, languages: &[&str], chosen: Chosen) {
        let mut listing = self.listing();
        listing.chosen = Some(chosen);
        self.open_with(languages, Some(listing));
    }

    fn add(&mut self, file: &str, language: Option<&str>) -> i64 {
        let id = self.now.tracks.len() as i64 + 1;
        self.now.tracks.push(OpenTrack {
            id,
            language: language.map(str::to_owned),
            rank: 0,
            file: Some(file.to_owned()),
        });
        id
    }

    /// A file of the server is handed over, and the engine loads it.
    fn arrive(&mut self, track: (i32, &str)) {
        self.now.served.push((track.0, path(track)));
        self.add(&path(track), Some(track.1));
        self.look();
    }

    fn fail(&mut self, failed: &[i32]) {
        self.now.failed = failed.to_vec();
        self.look();
    }

    fn look(&mut self) {
        for _ in 0..2 {
            let actions = self.memory.observe(&self.now);
            self.told(actions);
        }
    }

    fn told(&mut self, actions: Vec<Action>) {
        for action in &actions {
            if let Action::Delay(seconds) = action {
                self.now.asked_delay = *seconds;
            }
        }
        self.sent.extend(actions.iter().cloned());
        self.waiting.extend(actions);
        if self.at_once {
            self.answer();
        }
    }

    /// The engine does what it was told.
    fn answer(&mut self) {
        for action in std::mem::take(&mut self.waiting) {
            match action {
                Action::Select(id) | Action::Restore(id) => self.now.selected = id,
                // libmpv leaves both as they are when it has the track in the other place.
                Action::Second(id) if id.is_some() && id == self.now.selected => {}
                Action::Second(id) => self.now.other = id,
                Action::Delay(seconds) => self.now.delay = seconds,
            }
        }
    }

    fn ask(&mut self, request: Request, does: Action) {
        self.waiting.push(does);
        if self.at_once {
            self.answer();
        }
        let actions = self.memory.asked(request, &self.now);
        self.told(actions);
        self.look();
    }

    /// The viewer picks a track, or Off.
    fn choose(&mut self, id: Option<i64>) {
        self.ask(Request::Track(id), Action::Select(id));
    }

    fn set_delay(&mut self, seconds: f64) {
        self.now.asked_delay = seconds;
        self.ask(Request::Delay, Action::Delay(seconds));
    }

    /// The viewer adds a file.
    fn add_file(&mut self, file: &str) {
        let mut tracks = self.now.tracks.iter();
        let there = tracks.find(|track| track.file.as_deref() == Some(file));
        let id = there.map(|track| track.id);
        let id = id.unwrap_or_else(|| self.add(file, None));
        self.ask(Request::File(file.to_owned()), Action::Select(Some(id)));
    }

    fn film(&mut self, name: &str) {
        self.now.film = known(name);
    }

    /// The next episode opens at the address that `open` gives it.
    fn next(&mut self, name: &str, languages: &[&str]) {
        self.film(name);
        let location = format!("okpjellyfin://{}/Film.mkv", self.opened + 1);
        self.memory.follow(&location);
        self.open(languages);
    }

    fn clear(&mut self) {
        let lock = self.memory.lock_to_clear().unwrap();
        self.memory.clear(lock).unwrap();
    }

    fn on(&self) -> Option<i64> {
        self.now.selected
    }

    fn kept(&self, film: &str) -> Option<Pick> {
        self.memory.choices.choice(film)?.pick
    }

    fn kept_delay(&self, film: &str) -> Option<f64> {
        Some(self.memory.choices.choice(film)?.delay)
    }
}

#[test]
fn a_chosen_server_track_comes_back_when_it_has_arrived() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None, "nothing is chosen for the viewer");
    player.choose(Some(2));
    player.open(&[]);
    player.arrive(HEBREW);
    assert_eq!(player.on(), None, "the other one does not take its place");
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
    assert_eq!(player.sent, [Action::Select(Some(2))], "once");
    player.film("another");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
}

#[test]
fn two_tracks_of_a_language_are_told_by_their_files() {
    let mut player = Player::new("");
    let (first, second) = ((1, "rus"), (2, "rus"));
    player.server = vec![listed(first, 0), listed(second, 0)];
    player.open(&[]);
    player.now.served.push((1, path(first))); // the engine could not read this one
    player.arrive(second);
    player.choose(Some(1));
    assert_eq!(player.kept("film"), sidecar(second));
    player.open(&[]);
    player.arrive(first);
    assert_eq!(player.on(), None);
    player.arrive(second);
    assert_eq!(player.on(), Some(2));
}

#[test]
fn off_is_stronger_than_the_language_of_settings_and_the_films_own_track() {
    let mut player = Player::new("ru,rus");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2), "as with a local file");
    assert_eq!(
        player.memory.choices.choice("film"),
        None,
        "nobody chose it"
    );
    player.choose(None);
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    // It is that film's: another one that the viewer opens has its subtitles.
    player.film("another");
    player.open(&["eng"]);
    assert_eq!(player.on(), Some(1));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
}

#[test]
fn off_and_a_choice_made_while_files_arrive_stay() {
    let mut player = Player::new("ru,rus");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(None);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    player.film("second");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn a_choice_is_kept_when_the_engine_has_it_and_only_once() {
    let mut player = Player::new("");
    player.at_once = false;
    player.open(&["eng", "rus"]);
    player.choose(Some(2));
    assert_eq!(
        player.kept("film"),
        None,
        "the old one is still on the screen"
    );
    player.answer();
    player.look();
    assert_eq!(player.kept("film"), embedded(2, "rus"));
    player.now.selected = Some(1); // the engine's own doing
    player.look();
    assert_eq!(player.kept("film"), embedded(2, "rus"));

    // One that the engine never took is not kept, for no film.
    player.film("never");
    player.open(&["eng", "rus"]);
    player.choose(Some(2));
    player.film("another");
    player.open(&["eng", "rus"]);
    player.now.selected = Some(2);
    player.look();
    assert_eq!((player.kept("never"), player.kept("another")), (None, None));
}

#[test]
fn the_films_own_track_gives_way_only_when_its_language_is_known_and_another() {
    let mut player = Player::new("ru,rus");
    player.open(&["eng"]);
    assert_eq!(player.on(), Some(1), "until the better one is there");
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
    assert_eq!(player.kept("film"), None, "it is no choice of the viewer");
    for own in ["rus", "ru", "RU-ru", "und", ""] {
        player.open(&[own]);
        player.arrive(RUSSIAN);
        assert_eq!((player.on(), player.sent.len()), (Some(1), 0), "{own}");
    }
    // One that the viewer turned on stays, in any language.
    player.open(&["eng"]);
    player.choose(Some(1));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn a_track_carried_along_the_queue_stays_unless_the_film_has_its_own_choice() {
    let mut player = Player::new("ru,rus");
    for film in [known("film"), Film::Nobody] {
        player.now.film = film;
        player.now.carried = true;
        player.open(&["eng"]);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(1));
        player.open(&[]);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), None, "Off is carried on as well");
        assert!(player.sent.is_empty());
        player.now.carried = false;
        player.open(&["eng"]);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(2));
    }
    assert_eq!(player.memory.choices.choice("film"), None);
    player.film("own");
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    player.choose(Some(2));
    player.now.carried = true;
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
}

#[test]
fn a_remembered_track_that_is_gone_leaves_its_language_and_then_that_of_settings() {
    let mut player = Player::new("ru,rus");
    let renumbered = (9, "heb");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.server = vec![listed(RUSSIAN, 0), listed(renumbered, 0)];
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "Hebrew is still to come");
    player.arrive(renumbered);
    assert_eq!(player.on(), Some(3), "the same language by another number");
    player.server = vec![listed(RUSSIAN, 0)];
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2), "removed from the server");
    player.server = vec![listed(HEBREW, 0), listed(RUSSIAN, 0)];
    player.open(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    player.fail(&[4]);
    assert_eq!(player.on(), Some(1), "it could not be loaded");
    assert_eq!(player.kept("film"), sidecar(HEBREW), "and is still theirs");

    // A track inside the film, when that is another file now.
    player.film("file");
    player.server = vec![listed(RUSSIAN, 0)];
    player.open(&["eng", "heb"]);
    player.choose(Some(2));
    player.open(&["eng", "fra", "heb"]);
    assert_eq!(player.on(), Some(3));
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
}

#[test]
fn a_forced_track_does_not_replace_the_dialogue_of_another_language() {
    let mut player = Player::new("ru,rus");
    let (forced, deaf) = ((1, "rus"), (2, "rus"));
    player.server = vec![listed(forced, 2)];
    player.open(&["eng"]);
    player.arrive(forced);
    assert_eq!((player.on(), player.sent.len()), (Some(1), 0));
    player.server.push(listed(deaf, 1));
    player.open(&["eng"]);
    player.arrive(forced);
    assert_eq!(player.on(), Some(1));
    player.arrive(deaf);
    assert_eq!(
        player.on(),
        Some(3),
        "the one for the hard of hearing has it"
    );
}

#[test]
fn the_full_text_goes_before_the_others_whatever_comes_first() {
    let mut player = Player::new("ru,rus");
    let (forced, deaf, full) = ((1, "rus"), (2, "rus"), (3, "rus"));
    player.server = vec![listed(forced, 2), listed(deaf, 1), listed(full, 0)];
    player.open(&[]);
    player.arrive(forced);
    player.arrive(deaf);
    assert_eq!(player.on(), None, "the full one is still to come");
    player.arrive(full);
    assert_eq!(player.on(), Some(3));
    // One that cannot be loaded leaves its place to the next one.
    player.open(&[]);
    player.arrive(forced);
    player.arrive(deaf);
    player.fail(&[3]);
    assert_eq!(player.on(), Some(2));
    player.open(&[]);
    player.arrive(forced);
    player.fail(&[2, 3]);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn the_choice_on_the_page_goes_before_everything() {
    let mut player = Player::new("he,heb");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.set_delay(-1.0);
    let file = Chosen::File {
        path: "/tmp/page.srt".to_owned(),
        index: 7,
        language: "rus".to_owned(),
    };
    let pages = [
        (file, vec![], Some(1), sidecar(RUSSIAN)),
        (
            Chosen::Track(2),
            vec!["eng", "fre"],
            Some(2),
            embedded(2, "fre"),
        ),
        (Chosen::Off, vec!["eng"], None, Some(Pick::Off)),
    ];
    for (chosen, languages, on, kept) in pages {
        // The film opens with it already on the screen.
        player.open_with(&languages, None);
        if matches!(chosen, Chosen::File { .. }) {
            player.add("/tmp/page.srt", Some("rus"));
        }
        player.now.selected = on;
        player.look();
        player.arrive(HEBREW);
        assert_eq!(player.on(), on, "nothing is decided before it is known");
        let mut listing = player.listing();
        listing.chosen = Some(chosen);
        player.now.listing = Some(listing);
        player.look();
        assert_eq!(player.on(), on);
        assert_eq!(player.sent, [], "the delay is that of the Hebrew one");
        assert_eq!(player.kept("film"), kept);
        let hebrew = player.now.tracks.last().map(|track| track.id);
        player.choose(hebrew);
        assert_eq!(player.now.delay, -1.0);
    }
    // In a private session it holds as well, and nothing is kept.
    player.now.film = Film::Nobody;
    player.page(&[], Chosen::Off);
    player.arrive(HEBREW);
    assert_eq!(player.on(), None);
    player.film("private");
    player.look();
    assert_eq!((player.on(), player.kept("private")), (None, None));
}

#[test]
fn a_choice_on_the_page_that_could_not_be_read_at_once_still_wins() {
    let mut player = Player::new("he,heb");
    let page = Chosen::Missing {
        index: 7,
        language: "rus".to_owned(),
    };
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.page(&["eng"], page.clone());
    player.arrive(HEBREW);
    assert_eq!(
        player.on(),
        Some(1),
        "neither the remembered one nor Settings"
    );
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(3));
    assert_eq!(player.kept("film"), sidecar(RUSSIAN), "it is the viewer's");
    player.choose(Some(2));
    // It does not come at all, or nothing loads it.
    player.page(&[], page.clone());
    player.arrive(HEBREW);
    assert_eq!(player.on(), None);
    player.fail(&[7]);
    assert_eq!(player.on(), Some(1), "the remembered one");
    player.choose(None);
    player.now.loads = Loads::No;
    player.page(&["eng"], page.clone());
    assert_eq!(player.on(), None, "the remembered Off");
    player.now.loads = Loads::Yes;
    // What the viewer picks meanwhile stays.
    player.page(&["eng"], page);
    player.choose(Some(1));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn a_film_that_plays_before_its_account_is_known_waits_for_its_own_choice() {
    let mut player = Player::new("ru,rus");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(None);
    player.set_delay(-1.0);
    player.now.film = Film::Unknown;
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert!(player.sent.is_empty(), "nor the language of Settings");
    player.film("film");
    player.look();
    assert_eq!((player.on(), player.now.delay), (None, -1.0));
    // What the viewer does meanwhile is kept as soon as the account is known.
    player.now.film = Film::Unknown;
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.film("film");
    player.look();
    assert_eq!(player.on(), Some(1));
    assert_eq!(player.kept("film"), sidecar(HEBREW));
}

#[test]
fn the_next_episode_takes_over_the_language_or_off_and_never_the_delay() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose(Some(1));
    player.set_delay(-2.0);
    player.now.preferred = Some("ru,rus".to_owned());
    for episode in ["two", "three"] {
        player.next(episode, &["eng"]);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(1), "Hebrew is still to come");
        player.arrive(HEBREW);
        assert_eq!((player.on(), player.now.delay), (Some(3), 0.0), "{episode}");
        assert_eq!(player.kept(episode), None, "it is not chosen for this one");
    }
    player.choose(None);
    player.next("four", &["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    // Its own choice goes first, and is what the next one takes over.
    player.next("film", &[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
    player.server.clear();
    player.next("five", &["rus", "he-IL"]);
    assert_eq!(player.on(), Some(2), "inside the film, by another name");
}

#[test]
fn an_event_driven_queue_carries_a_choice_but_not_its_delay() {
    for selected in [Some(1), None] {
        let mut player = Player::new("rus");
        player.open(&[]);
        player.memory.enters_run(1, &player.now);
        player.arrive(HEBREW);
        player.choose(selected);
        player.now.asked_delay = -2.0;
        player.now.delay = -2.0;
        player.memory.asked(Request::Delay, &player.now);
        player.memory.settle(Some(&player.now));

        player.film("next");
        player.now.location = "okpjellyfin://next/movie.mkv".to_owned();
        player.now.opening += 1;
        player.now.tracks.clear();
        player.now.served.clear();
        player.now.selected = None;
        player.now.delay = 0.0;
        player.now.asked_delay = 0.0;
        player.memory.enters_run(1, &player.now);
        player.look();
        player.arrive(RUSSIAN);
        player.arrive(HEBREW);
        assert_eq!(player.now.selected, selected.map(|_| 2));
        assert_eq!(player.now.delay, 0.0);
        assert_eq!(player.kept_delay("film"), Some(-2.0));
    }
}

#[test]
fn retrying_an_unseen_film_in_a_new_queue_keeps_its_own_choice() {
    for chosen_on_page in [false, true] {
        let mut player = Player::new("rus");
        player.open_in_run(1, &["eng", "heb"], Some(player.listing()));
        player.choose(Some(2));
        player.set_delay(-2.0);
        assert_eq!(player.now.delay, -2.0);

        player.film("next");
        player.now.again = true;
        let mut listing = player.listing();
        if chosen_on_page {
            listing.chosen = Some(Chosen::Track(1));
        }
        player.open_in_run(2, &["rus", "heb"], Some(listing));
        player.arrive(HEBREW);
        assert_eq!((player.on(), player.now.delay), (Some(1), 0.0));
        assert_eq!(
            player.kept("next"),
            chosen_on_page.then(|| embedded(1, "rus")).flatten()
        );
    }
}

#[test]
fn retrying_an_unseen_row_carries_the_queue_language_without_the_delay() {
    let mut player = Player::new("rus");
    player.open_in_run(1, &["eng", "heb"], Some(player.listing()));
    player.choose(Some(2));
    player.set_delay(-2.0);
    assert_eq!(player.now.delay, -2.0);

    player.film("next");
    player.now.again = true;
    player.open_in_run(1, &["eng", "rus", "heb"], Some(player.listing()));
    assert_eq!((player.on(), player.now.delay), (Some(3), 0.0));
    assert_eq!(player.kept("next"), None);
}

#[test]
fn a_queue_step_takes_nothing_from_a_private_session() {
    let mut player = Player::new("");
    player.open_in_run(1, &["eng", "heb"], Some(player.listing()));
    assert_eq!(player.on(), Some(1));
    player.now.film = Film::Nobody;
    player.open_in_run(2, &["eng", "heb"], Some(player.listing()));
    player.choose(Some(2));
    player.film("next");
    player.open_in_run(2, &["eng", "heb"], Some(player.listing()));
    assert_eq!(player.on(), Some(1));
    assert_eq!(player.kept("next"), None);
}

#[test]
fn carried_off_waits_for_the_films_remembered_subtitle() {
    let mut player = Player::new("rus");
    player.open_in_run(1, &[], Some(player.listing()));
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.film("previous");
    player.open_in_run(1, &["eng"], Some(player.listing()));
    player.choose(None);

    player.film("film");
    player.now.carried = true;
    player.open_in_run(1, &[], Some(player.listing()));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(2));
}

#[test]
fn the_queue_language_survives_rows_with_a_carried_track() {
    let mut player = Player::new("rus");
    player.open_in_run(1, &["eng", "heb", "heb"], Some(player.listing()));
    player.choose(Some(3));
    for film in ["two", "three"] {
        player.film(film);
        player.now.carried = true;
        player.open_in_run(1, &["eng", "heb", "heb"], None);
        player.now.selected = Some(3);
        player.now.listing = Some(player.listing());
        player.look();
        player.arrive(HEBREW);
        assert_eq!(player.on(), Some(3));
        assert_eq!(player.kept(film), None);
    }
    player.film("four");
    player.now.carried = false;
    player.open_in_run(1, &["eng"], Some(player.listing()));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(3));
}

#[test]
fn an_episode_without_the_language_goes_back_to_settings_and_another_film_takes_nothing() {
    let mut player = Player::new("ru,rus");
    player.server = vec![listed(RUSSIAN, 0)];
    player.open(&["rus", "heb"]);
    player.choose(Some(2));
    player.next("two", &["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2), "no Hebrew here, so Russian");
    player.next("three", &["heb"]);
    player.film("film");
    player.open(&["rus", "heb"]);
    assert_eq!(player.on(), Some(2));
    player.memory.follow("okpjellyfin://never/Film.mkv"); // it was not opened after all
    player.film("another");
    player.open(&["eng", "heb"]);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn the_next_episode_takes_nothing_from_a_private_session_or_a_cleared_history() {
    let mut player = Player::new("");
    player.now.film = Film::Nobody;
    player.open(&["eng", "heb"]);
    player.choose(Some(2));
    player.next("two", &["eng", "heb"]);
    assert_eq!(player.on(), Some(1));
    player.film("film");
    player.open(&["eng", "heb"]);
    player.choose(Some(2));
    player.clear();
    player.next("three", &["eng", "heb"]);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn a_language_has_one_name_whatever_the_film_or_the_server_calls_it() {
    let french = (7, "fre");
    let mut player = Player::new("fr,fra");
    player.server = vec![listed(french, 0)];
    player.open(&[]);
    player.arrive(french);
    assert_eq!(player.on(), Some(1));
    for (one, other) in [
        ("en-US", "eng"),
        ("ger", "deu"),
        ("de", "ger"),
        ("iw", "heb"),
        ("RUS", "ru_RU"),
        ("cze", "cs"),
        ("mac", "mkd"),
    ] {
        assert!(Language::name_of_tag(Some(one)).is_some());
        assert_eq!(
            Language::name_of_tag(Some(one)),
            Language::name_of_tag(Some(other)),
            "{one}"
        );
    }
    assert_ne!(
        Language::name_of_tag(Some("ru")),
        Language::name_of_tag(Some("uk"))
    );
    assert_eq!(
        Language::name_of_tag(Some("x-klingon")).as_deref(),
        Some("x")
    );
    for nothing in ["und", "", " ", "zxx", "mul"] {
        assert_eq!(Language::name_of_tag(Some(nothing)), None);
    }
}

#[test]
fn a_track_is_turned_on_only_once_the_engine_has_its_file() {
    let mut player = Player::new("ru,rus");
    player.open(&[]);
    player.now.served = vec![(7, path(RUSSIAN))];
    player.look();
    assert!(player.sent.is_empty(), "it is still loading");
    player.add(&path(RUSSIAN), Some("rus"));
    player.look();
    assert_eq!(player.on(), Some(1));
    assert_eq!(player.sent, [Action::Select(Some(1))], "once");
}

#[test]
fn a_choice_of_a_track_that_is_not_reported_yet_is_kept_when_it_is() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(RUSSIAN);
    let tracks = std::mem::take(&mut player.now.tracks);
    player.choose(Some(1));
    player.set_delay(-2.0);
    assert_eq!(player.memory.choices.choice("film"), None);
    player.now.tracks = tracks;
    player.look();
    assert_eq!(player.kept("film"), sidecar(RUSSIAN));
    player.look();
    assert_eq!(player.kept_delay("film"), Some(-2.0));
    assert!(player.sent.is_empty());
}

#[test]
fn a_row_that_opens_again_at_the_same_address_begins_anew() {
    let mut player = Player::new("ru,rus");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose(None);
    // Repeat One: the film is loaded again, with a track of its own turned on.
    player.now.opening = 1;
    let listing = Some(player.listing());
    player.load(&["eng"], listing.clone());
    assert_eq!(player.on(), None, "the remembered Off");
    player.film("another");
    player.now.opening = 2;
    player.load(&[], listing);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "nothing is left of the choice before");
}

/// Retry, or a film that comes back from under a song. macOS leaves this to its session.
#[test]
fn a_film_that_loads_once_more_goes_on_with_a_choice_that_is_written_nowhere() {
    let mut player = Player::new("ru,rus");
    player.now.film = Film::Nobody;
    player.open(&["eng"]);
    player.arrive(HEBREW);
    player.at_once = false; // the engine needs a moment
    player.choose(Some(2));
    player.answer();
    player.look();
    player.at_once = true;
    let listing = Some(player.listing());
    player.now.opening = 1;
    player.now.again = true;
    player.load(&["eng"], listing.clone());
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "Hebrew is still to come");
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(3));
    // Off, and the film loads again before the engine has answered.
    player.at_once = false;
    player.choose(None);
    player.at_once = true;
    player.now.opening = 5;
    player.load(&["eng"], listing.clone());
    player.arrive(HEBREW);
    assert_eq!(player.on(), None);
    player.choose(Some(2));
    // The session is over: the film goes on, and nothing of it is written down.
    player.film("film");
    player.now.opening = 2;
    player.load(&["eng"], listing.clone());
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(2));
    assert_eq!(player.memory.choices.choice("film"), None);
    // Opened by the viewer it is a new film.
    player.now.again = false;
    player.now.opening = 3;
    player.load(&["eng"], listing);
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn a_choice_right_before_the_film_loads_again_is_kept_too() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.arrive(HEBREW);
    player.choose(Some(2));
    for (choice, kept) in [(None, Some(Pick::Off)), (Some(2), sidecar(HEBREW))] {
        let before = player.kept("film");
        player.at_once = false;
        player.choose(choice);
        assert_eq!(player.kept("film"), before, "the engine does not have it");
        player.at_once = true;
        player.now.opening += 1;
        player.now.again = true;
        let listing = Some(player.listing());
        player.load(&["eng"], listing);
        player.arrive(HEBREW);
        assert_eq!((player.on(), player.kept("film")), (choice, kept));
    }
    // With its own kind, and not that of the track before.
    player.server.clear();
    let film = ["eng", "rus", "rus!"];
    player.open(&film);
    for (choice, rank) in [(2, 0), (3, 2), (2, 0)] {
        player.at_once = false;
        player.choose(Some(choice));
        player.at_once = true;
        player.now.opening += 1;
        player.now.again = true;
        let listing = Some(player.listing());
        player.load(&film, listing);
        assert_eq!(player.on(), Some(choice));
        let kept = player.memory.choices.choice("film").unwrap();
        assert_eq!((kept.pick, kept.rank), (embedded(choice, "rus"), rank));
    }
}

/// The next film, the end of the player and a private session do not wait for a poll.
#[test]
fn a_choice_right_before_the_film_goes_is_kept_and_goes_on() {
    for (choice, kept) in [(None, Some(Pick::Off)), (Some(3), sidecar(RUSSIAN))] {
        let mut player = Player::new("");
        player.open(&["eng"]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        player.choose(Some(2));
        player.set_delay(1.0);
        player.at_once = false;
        player.choose(choice);
        player.set_delay(-2.0);
        assert_eq!(player.kept("film"), sidecar(HEBREW), "the polls are behind");
        assert!(player.memory.waits());
        player.answer();
        player.memory.settle(Some(&player.now));
        assert!(!player.memory.waits());
        assert_eq!(player.kept("film"), kept);
        assert_eq!(player.kept_delay("film"), Some(-2.0));
        player.at_once = true;
        player.next("two", &["eng"]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), choice);
    }
}

#[test]
fn a_choice_that_the_engine_refused_is_not_kept_when_the_film_goes() {
    let mut player = Player::new("");
    player.open(&["eng", "rus"]);
    player.at_once = false;
    player.choose(Some(2));
    player.set_delay(-2.0);
    player.memory.settle(Some(&player.now));
    player.memory.settle(None);
    assert_eq!(player.memory.choices.choice("film"), None);
    // Nor is what the engine shows of the next film.
    player.answer();
    player.now.location = "okpjellyfin://next/Film.mkv".to_owned();
    player.memory.settle(Some(&player.now));
    assert_eq!(player.memory.choices.choice("film"), None);
}

#[test]
fn a_delay_right_before_the_film_loads_again_is_kept_too() {
    let mut player = Player::new("");
    player.open(&[]);
    player.set_delay(1.0);
    player.at_once = false;
    player.set_delay(-2.0);
    player.at_once = true;
    player.now.opening = 1;
    player.now.again = true;
    let listing = Some(player.listing());
    player.load(&[], listing.clone());
    let newest = |it: &Action| *it == Action::Delay(-2.0);
    assert!(player.sent.iter().all(newest), "not the older one");
    player.now.delay = -2.0; // the shell gives a film that loads again its delay
    player.look();
    player.look();
    assert_eq!(player.kept_delay("film"), Some(-2.0));
    // The time of a file added by hand is not that of the film.
    player.add_file(MINE);
    player.at_once = false;
    player.set_delay(-3.0);
    player.at_once = true;
    player.now.opening = 2;
    player.load(&[], listing);
    player.now.delay = -3.0;
    player.look();
    player.look();
    assert_eq!(player.kept_delay("film"), Some(-2.0));
}

#[test]
fn a_delay_is_written_once_it_rests() {
    let mut player = Player::new("");
    player.open(&[]);
    for step in 1..20 {
        player.now.asked_delay = f64::from(step);
        player.now.delay = f64::from(step);
        player.memory.asked(Request::Delay, &player.now);
        if step % 3 == 0 {
            player.memory.observe(&player.now); // a poll while the key is held
        }
        assert_eq!(player.kept_delay("film"), None);
    }
    player.look();
    assert_eq!(player.kept_delay("film"), Some(19.0));
    // The film goes before that, without a word.
    player.now.asked_delay = 5.0;
    player.now.delay = 5.0;
    player.memory.asked(Request::Delay, &player.now);
    player.film("another");
    player.open(&[]);
    assert_eq!(player.kept_delay("film"), Some(5.0));
    assert_eq!(player.kept_delay("another"), None);
    // The same film, opened anew at once, begins with it.
    player.film("film");
    player.open(&[]);
    player.now.asked_delay = 6.0;
    player.now.delay = 6.0;
    player.memory.asked(Request::Delay, &player.now);
    player.open(&[]);
    assert_eq!(player.now.delay, 6.0);
}

#[test]
fn events_do_not_age_a_delay_and_a_paused_film_can_save_it_with_timed_samples() {
    let mut player = Player::new("");
    player.open(&[]);
    for step in 1..10 {
        player.now.asked_delay = f64::from(step) / 2.0;
        player.now.delay = player.now.asked_delay;
        player.memory.asked_event(Request::Delay, &player.now);
        for _ in 0..10 {
            player.memory.observe_event(&player.now);
        }
        assert!(player.memory.delay_pending());
        assert_eq!(player.kept_delay("film"), None);
    }
    for _ in 0..Rules::RESTS {
        player.memory.observe(&player.now);
    }
    assert!(!player.memory.delay_pending());
    assert_eq!(player.kept_delay("film"), Some(4.5));
}

/// A delay is written some polls after the viewer moved it. What another player does meanwhile is
/// the newer one.
#[test]
fn a_delay_is_as_old_as_the_key_that_moved_it() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("jellyfin-subtitles.json");
    let moved = |delay: f64| {
        let mut player = Player::new("");
        player.memory = SubtitleMemory::new(SubtitleChoices::at(file.clone()));
        player.open(&["eng"]);
        player.now.asked_delay = delay;
        player.now.delay = delay;
        player.memory.asked(Request::Delay, &player.now);
        player
    };
    let mut other = SubtitleMemory::new(SubtitleChoices::at(file.clone()));

    let mut player = moved(1.0);
    let lock = other.lock_to_clear().unwrap();
    other.clear(lock).unwrap();
    player.look();
    assert!(!file.exists(), "the history was cleared after that");

    let mut player = moved(1.0);
    an_older_player_moves(&mut other.choices, 3.0);
    player.look();
    assert_eq!(player.kept_delay("film"), Some(3.0));

    // A track that was chosen here in the meantime does not make it older.
    let mut player = moved(2.0);
    player.now.selected = None;
    player.memory.asked(Request::Track(None), &player.now);
    assert_eq!(player.kept("film"), Some(Pick::Off));
    player.look();
    let choice = player.memory.choices.choice("film").unwrap();
    let delays: Vec<_> = choice.delays.unwrap().into_values().collect();
    assert_eq!((choice.delay, delays), (0.0, vec![2.0]), "of the track");
    assert_eq!(player.kept("film"), Some(Pick::Off));
}

/// The engine has let go of the tracks by then, and still has the delay.
#[test]
fn a_delay_right_before_the_end_of_the_film_is_kept_but_not_that_of_an_added_file() {
    for added in [false, true] {
        let mut player = Player::new("");
        player.open(&["eng"]);
        if added {
            player.add_file(MINE);
        }
        player.at_once = false;
        player.set_delay(-2.0);
        (player.now.tracks, player.now.selected) = (vec![], None);
        player.answer();
        player.memory.settle(Some(&player.now));
        // The one of the film. The file has its own beside it.
        let kept = player.memory.choices.choice("film").unwrap();
        assert_eq!(kept.delay, if added { 0.0 } else { -2.0 });
        assert_eq!(kept.delays.unwrap().len(), 1);
    }
}

/// A track comes along the queue, and the poll still shows what was on before that.
#[test]
fn a_remembered_choice_wins_over_a_track_that_the_poll_does_not_show_yet() {
    for (choice, own, carried) in [(Some(1), Some(1), None), (None, None, Some(2))] {
        let mut player = Player::new("");
        player.open(&["eng", "rus"]);
        player.choose(choice);
        let listing = Some(player.listing());
        player.now.carried = true;
        player.now.opening += 1;
        player.at_once = false;
        player.now.selected = own;
        player.now.listing = listing;
        player.look();
        assert_eq!(player.sent, [Action::Restore(choice)], "once");
        player.now.selected = carried;
        player.answer();
        assert_eq!(player.on(), choice);
    }
}

/// Z is left, the viewer opens another film by hand, and that one never plays.
#[test]
fn a_film_opened_by_hand_that_never_loads_hands_on_nothing_of_the_one_before() {
    for broken in [true, false] {
        let mut player = Player::new("ru,rus");
        player.open(&["eng"]);
        player.choose(None);
        if broken {
            player.memory.breaks_off();
        }
        // Without it a row was skipped that did not load, and the queue goes on.
        player.next("two", &["eng"]);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), broken.then_some(2));
        assert_eq!(player.kept("film"), Some(Pick::Off));
    }
}

#[test]
fn a_delay_stays_with_its_own_file() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(RUSSIAN);
    player.choose(Some(1));
    player.add_file(MINE);
    player.set_delay(-3.0);
    player.open(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
    assert_eq!(player.now.delay, 0.0, "that was the time of the added file");
    player.set_delay(1.5);
    player.add_file(MINE);
    player.set_delay(-3.0);
    player.open(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.now.delay, 1.5);
    // A file of the server that was chosen on the page is the server's.
    player.film("page");
    let mut listing = player.listing();
    listing.chosen = Some(Chosen::File {
        path: "/tmp/page.srt".to_owned(),
        index: 7,
        language: "rus".to_owned(),
    });
    player.open_with(&[], Some(listing));
    player.add("/tmp/page.srt", Some("rus"));
    player.now.selected = Some(1);
    player.look();
    player.set_delay(2.0);
    assert_eq!(player.kept_delay("page"), Some(2.0));
}

#[test]
fn a_choice_made_before_the_film_is_known_stays() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.set_delay(-1.0);
    player.open_with(&["eng"], None);
    player.set_delay(2.0);
    player.choose(None);
    player.now.listing = Some(player.listing());
    player.arrive(HEBREW);
    assert_eq!((player.on(), player.now.delay), (None, 0.0));
    player.choose(Some(1));
    assert_eq!(player.now.delay, 2.0);
    player.choose(Some(2));
    assert_eq!(player.now.delay, -1.0);
}

#[test]
fn without_a_list_the_files_that_are_there_are_still_used() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(HEBREW);
    player.choose(Some(1));
    player.film("another");
    player.now.preferred = Some("ru,rus".to_owned());
    player.open_with(&["eng"], None);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "it may still come");
    player.now.listing = Some(Listing::default());
    player.look();
    assert_eq!(player.on(), Some(3));
    player.film("film");
    player.open_with(&[], Some(Listing::default()));
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(1), "and so is the remembered choice");
}

#[test]
fn the_reply_about_the_open_film_is_understood() {
    let chosen = |chosen: Value| Listing::from_reply(&json!({"chosen": chosen})).chosen;
    assert_eq!(chosen(json!({"off": {}})), Some(Chosen::Off));
    assert_eq!(chosen(json!({"track": {"id": 2}})), Some(Chosen::Track(2)));
    let (index, language) = (3, "rus".to_owned());
    assert_eq!(
        chosen(json!({"missing": {"index": 3, "language": "rus"}})),
        Some(Chosen::Missing {
            index,
            language: language.clone()
        })
    );
    assert_eq!(
        chosen(json!({"file": {"path": "/a", "index": 3, "language": "rus"}})),
        Some(Chosen::File {
            path: "/a".to_owned(),
            index,
            language
        })
    );
    let listing = Listing::from_reply(&json!({"item": "a", "edition": "b", "tracks": [
        {"index": 1, "language": "rus", "forced": true},
        {"index": 2, "language": "rus", "hearingImpaired": true},
        {"index": 3, "language": "rus"},
    ]}));
    let ranks: Vec<_> = listing.tracks.unwrap().iter().map(|it| it.rank).collect();
    assert_eq!(ranks, [2, 1, 0]);
    assert_eq!(listing.item.as_deref(), Some("a"));
    assert_eq!(Listing::from_reply(&json!({})), Listing::default());
}

#[test]
fn an_embedded_track_comes_back_only_in_the_same_file() {
    let mut player = Player::new("");
    player.open(&["eng", "rus"]);
    player.choose(Some(2));
    player.open(&["eng", "rus"]);
    assert_eq!(player.on(), Some(2));
    player.open(&["eng", "fre"]);
    assert_eq!(player.on(), Some(1));
}

#[test]
fn the_delay_comes_back_and_can_be_taken_away() {
    let mut player = Player::new("");
    player.open(&[]);
    player.set_delay(-2.4);
    player.open(&[]);
    assert_eq!((player.on(), player.now.delay), (None, -2.4));
    player.set_delay(0.0);
    player.open(&[]);
    assert_eq!(player.now.delay, 0.0);
    assert!(player.sent.is_empty());

    // One that is overtaken before the engine gets to it does not stop the keeping.
    player.set_delay(-2.4);
    player.at_once = false;
    player.open(&[]);
    player.waiting.clear();
    for delay in [1.0, 1.5] {
        player.set_delay(delay);
        player.answer();
        player.look();
        player.look();
        assert_eq!(player.kept_delay("film"), Some(delay));
    }
}

#[test]
fn only_the_viewer_turns_subtitles_off_and_moves_the_delay() {
    // What the engine shows for a moment while files change.
    fn lose(player: &mut Player) {
        let now = &mut player.now;
        (now.tracks, now.selected) = (vec![], None);
        (now.delay, now.asked_delay) = (0.0, 0.0);
        player.look();
    }
    type Happens = fn(&mut Player);
    let moments: [(&str, Happens); 4] = [
        ("the end of the file", lose),
        ("another film begins", |player| {
            lose(player);
            player.film("another");
            player.open(&[]);
            lose(player);
            assert_eq!(player.memory.choices.choice("another"), None);
        }),
        ("a private session and back", |player| {
            player.now.film = Film::Nobody;
            lose(player);
            player.film("film");
            player.look();
        }),
        ("a file added by hand", |player| {
            player.add_file(MINE);
            lose(player);
        }),
    ];
    for (moment, happens) in moments {
        let mut player = Player::new("");
        player.open(&[]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        player.choose(Some(2));
        player.set_delay(-2.4);
        happens(&mut player);
        assert_eq!(player.kept("film"), sidecar(RUSSIAN), "{moment}");
        assert_eq!(player.kept_delay("film"), Some(-2.4), "{moment}");
    }
}

#[test]
fn nothing_of_a_private_session_is_kept() {
    let mut player = Player::new("");
    player.now.film = Film::Nobody;
    player.open(&[]);
    player.arrive(RUSSIAN);
    player.choose(Some(1));
    player.set_delay(1.0);
    player.film("film"); // the session ends while the film goes on
    player.look();
    assert_eq!(player.memory.choices.choice("film"), None);
    // It ends before the engine has what was chosen in it.
    player.now.film = Film::Nobody;
    player.at_once = false;
    player.choose(None);
    player.film("film");
    player.look();
    player.answer();
    player.look();
    assert_eq!(player.on(), None);
    assert_eq!(player.memory.choices.choice("film"), None);
    player.choose(Some(1));
    player.now.film = Film::Nobody; // and one begins before the engine has answered
    player.look();
    player.answer();
    player.look();
    player.film("film");
    player.look();
    assert_eq!(player.memory.choices.choice("film"), None);
}

#[test]
fn a_choice_made_before_the_film_was_seen_is_not_taken_back() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(RUSSIAN);
    player.choose(Some(1));
    player.now.location = "okpjellyfin://new/Film.mkv".to_owned();
    player.choose(None);
    assert_eq!((player.on(), player.kept("film")), (None, Some(Pick::Off)));
}

#[test]
fn accounts_films_and_editions_have_choices_of_their_own() {
    let films = [
        Film::of("anna", "a1", ""),
        Film::of("boris", "a1", ""),
        Film::of("anna", "a1", "4K"),
        Film::of("anna", "a2", ""),
    ];
    for (at, film) in films.iter().enumerate() {
        assert!(!films[..at].contains(film));
        assert!(film.key().is_some_and(|key| key.len() == 64));
    }
    // SHA-256 of the three lines, as `JellyfinSubtitleMemory.digest` has it.
    let abc = "ea7fb08b7a2dc4619ffb7c7bb38d95a2047935fa165d71b12efd3852a2e6d0cc";
    assert_eq!(Film::of("a", "b", "c"), known(abc));
}

#[test]
fn choices_are_on_disk_and_go_with_the_history() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("data/jellyfin-subtitles.json");
    let restarted = || SubtitleMemory::new(SubtitleChoices::at(file.clone()));
    let mut player = Player::new("");
    player.memory = restarted();
    player.now.film = Film::of("account", "26d0a6ed", "edition");
    player.open(&[]);
    player.arrive(RUSSIAN);
    player.choose(Some(1));
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("26d0a6ed") && !saved.contains("account"));
    player.memory = restarted();
    player.open(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "after a restart");
    player.clear();
    assert!(!file.exists());
    player.choose(None);
    assert!(
        !file.exists(),
        "the open film is kept when it is opened anew"
    );
    player.open(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
    player.choose(Some(1));
    assert!(file.exists());
}

/// The viewer chose track `id` among `languages`. Nothing comes from the server.
fn viewer_of(languages: &[&str], id: i64) -> Player {
    let mut player = Player::new("");
    player.server.clear();
    player.open(languages);
    player.choose(Some(id));
    player
}

#[test]
fn the_language_comes_back_as_the_full_track_whatever_stands_first() {
    let mut player = viewer_of(&["eng", "rus"], 2);
    for (languages, on, why) in [
        (
            &["eng", "rus!", "rus"][..],
            3,
            "the forced one stands first",
        ),
        (&["eng", "rus!", "rus~", "rus"][..], 4, "all three kinds"),
        (&["eng", "rus!", "rus~"][..], 3, "no full one"),
        (&["eng", "rus!"][..], 1, "a forced one replaces nothing"),
        (
            &["rus!", "rus"][..],
            2,
            "the engine began with the forced one",
        ),
        (&["rus!"][..], 1, "there is nothing else"),
        (
            &["rus", "rus!"][..],
            1,
            "the engine began with the full one",
        ),
    ] {
        player.next(why, languages);
        assert_eq!(player.on(), Some(on), "{why}");
        assert_eq!(player.kept(why), None, "it is not chosen for this one");
    }
}

#[test]
fn a_full_track_of_the_server_goes_before_a_forced_one_inside_the_film() {
    let mut player = viewer_of(&["eng", "rus"], 2);
    player.server = vec![listed(RUSSIAN, 0)];
    for languages in [["eng", "rus!"], ["rus!", "eng"], ["eng", "rus~"]] {
        player.next("two", &languages);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(3), "{languages:?}");
    }
    // It cannot be loaded, and the engine began with the forced one.
    player.next("three", &["rus!", "eng"]);
    player.fail(&[RUSSIAN.0]);
    assert_eq!(player.on(), Some(1));
}

/// The film was opened by itself, and the forced track inside it came on for want of another one in the
/// language that was chosen last or that Settings name.
#[test]
fn a_full_track_of_the_server_goes_before_a_forced_one_that_came_on_by_itself() {
    let forced = (9, "rus");
    let opens = |server: &[Listed], is_listed: bool| {
        let mut player = Player::new("rus,heb");
        player.server = server.to_vec();
        let mut listing = player.listing();
        if !is_listed {
            listing.tracks = None;
        }
        player.open_with(&["rus!"], Some(listing));
        assert_eq!(player.on(), Some(1), "until the full one is there");
        player
    };
    let all = [listed(HEBREW, 0), listed(forced, 2), listed(RUSSIAN, 0)];
    for is_listed in [true, false] {
        // The full one comes after others, and also long after the film has begun.
        for polls in [0, 20] {
            let mut player = opens(&all, is_listed);
            player.arrive(HEBREW);
            assert_eq!(player.on(), Some(1), "another language is no reason");
            for _ in 0..polls {
                player.look();
            }
            player.arrive(RUSSIAN);
            assert_eq!(player.on(), Some(3), "listed: {is_listed}, {polls}");
            player.look();
            assert_eq!(player.sent, [Action::Select(Some(3))], "once");
        }
    }
    // It does not load, or the server has only another forced one: the one inside stays.
    let mut player = opens(&all, true);
    player.fail(&[RUSSIAN.0]);
    player.arrive(forced);
    assert_eq!(player.on(), Some(1));
    let mut player = opens(&[listed(forced, 2)], true);
    player.arrive(forced);
    assert_eq!(player.on(), Some(1));

    // One that the viewer chose is theirs, now and when the film opens again.
    let mut player = opens(&all, true);
    player.choose(Some(1));
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1));
    player.open(&["rus!"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "and in the next opening");
}

/// The automatic loading of external subtitles is off, and the server still names its files.
#[test]
fn nothing_waits_for_a_file_that_nothing_loads() {
    let mut player = viewer_of(&["eng", "rus"], 2);
    player.now.loads = Loads::No;
    player.server = vec![listed(RUSSIAN, 0), listed((9, "rus"), 2)];
    player.next("two", &["eng", "rus~"]);
    assert_eq!(player.on(), Some(2));
    player.open(&["eng", "rus!"]);
    player.choose(Some(2));
    player.next("three", &["rus"]);
    assert_eq!(player.on(), None, "there is no forced one");
}

#[test]
fn a_forced_track_that_the_viewer_chose_goes_on_as_a_forced_one() {
    let mut player = viewer_of(&["eng", "rus", "rus!"], 3);
    player.now.preferred = Some("ru,rus".to_owned());
    for (languages, on, why) in [
        (
            &["eng", "rus", "rus!"][..],
            Some(3),
            "the forced one stands last",
        ),
        (
            &["rus", "rus!"][..],
            Some(2),
            "the engine began with the full one",
        ),
        (&["rus"][..], None, "there is only the full one"),
        (
            &["eng", "rus"][..],
            Some(1),
            "the film's own in another language",
        ),
        (
            &["rus~", "rus!"][..],
            Some(2),
            "it is not forgotten on the way",
        ),
    ] {
        player.next(why, languages);
        assert_eq!(player.on(), on, "{why}");
    }
    // That of the server as well, and never its full one.
    let forced = (9, "rus");
    player.server = vec![listed(RUSSIAN, 0), listed(forced, 2)];
    player.next("both", &["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "the forced one is still to come");
    player.arrive(forced);
    assert_eq!(player.on(), Some(3));
    player.server = vec![listed(RUSSIAN, 0)];
    player.next("full", &[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
}

#[test]
fn a_track_for_the_hard_of_hearing_goes_on_as_one() {
    let mut player = viewer_of(&["eng", "eng~"], 2);
    for (languages, on) in [
        (&["eng", "eng!", "eng~"][..], 3),
        (&["rus", "eng!", "eng"][..], 3),
        (&["rus", "eng", "eng~"][..], 3),
    ] {
        player.next("next", languages);
        assert_eq!(player.on(), Some(on), "{languages:?}");
    }
}

#[test]
fn a_kind_that_was_chosen_on_the_server_goes_on_too() {
    let forced = (9, "rus");
    let mut player = Player::new("");
    player.server = vec![listed(RUSSIAN, 0), listed(forced, 2)];
    player.open(&[]);
    player.arrive(RUSSIAN);
    player.arrive(forced);
    player.choose(Some(2));
    player.next("two", &["rus", "rus!"]);
    player.arrive(RUSSIAN);
    player.arrive(forced);
    assert_eq!(player.on(), Some(4), "again the one of the server");
}

#[test]
fn a_chosen_track_that_is_gone_leaves_its_kind_also_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("choices.json");
    let restarted = || SubtitleMemory::new(SubtitleChoices::at(file.clone()));
    let mut player = Player::new("");
    player.memory = restarted();
    player.server.clear();
    player.open(&["eng", "rus", "rus!"]);
    player.choose(Some(3));
    player.memory = restarted();
    player.open(&["eng", "rus", "rus!"]);
    assert_eq!(player.on(), Some(3), "the choice for this very film");
    player.open(&["eng", "rus!", "rus", "heb"]);
    assert_eq!(player.on(), Some(3), "it is there, whatever it is now");
    player.open(&["eng", "rus!"]);
    assert_eq!(player.on(), Some(2));
    // A file of before says nothing of the kind.
    let text = std::fs::read_to_string(&file).unwrap();
    let old = text.replace("\"rank\":2,", "").replace(",\"rank\":2", "");
    assert_ne!(old, text);
    std::fs::write(&file, old).unwrap();
    player.memory = restarted();
    player.open(&["heb", "rus!", "eng", "eng", "rus"]);
    assert_eq!(player.on(), Some(5), "the full one");
    // The full text goes without a kind again.
    player.choose(Some(5));
    player.choose(Some(2));
    assert!(std::fs::read_to_string(&file).unwrap().contains("rank"));
    player.choose(Some(5));
    assert!(!std::fs::read_to_string(&file).unwrap().contains("rank"));
}

/// #1760: a film opens again with the subtitles off, as it was left, and nothing chosen by a page.
#[test]
fn a_film_that_opens_without_subtitles_still_gets_the_remembered_ones() {
    let mut player = Player::new("he,heb");
    player.open(&["eng"]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    let russian = player.now.tracks.last().unwrap().id;
    player.choose(Some(russian));
    let kept = player.kept("film");
    assert_eq!(kept, sidecar(RUSSIAN));
    let listing = player.listing();
    player.open_with(&["eng"], None);
    player.now.selected = None;
    player.now.listing = Some(listing);
    player.look();
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(russian));
    assert_eq!(player.kept("film"), kept);
}

/// #1753: the files are asked for once more after a private session, and this one is good then.
#[test]
fn a_remembered_file_that_could_not_be_read_comes_back_when_it_can() {
    let mut player = Player::new("he,heb");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose(Some(2));
    let again = |player: &mut Player| {
        player.open(&[]);
        player.fail(&[RUSSIAN.0]);
        player.arrive(HEBREW);
        assert_eq!(player.on(), Some(1), "that of Settings meanwhile");
    };
    again(&mut player);
    player.fail(&[]);
    assert_eq!(player.on(), Some(1), "it is still on its way");
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
    assert_eq!(player.kept("film"), sidecar(RUSSIAN));
    // The film goes back to it once.
    player.now.selected = Some(1);
    player.fail(&[RUSSIAN.0]);
    player.fail(&[]);
    assert_eq!(player.on(), Some(1));
    // What the viewer does meanwhile wins.
    again(&mut player);
    player.choose(None);
    player.fail(&[]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
}

impl Player {
    /// On, and nothing comes any more. The film is of nobody from then on, also afterwards.
    fn private_session(&mut self) {
        self.now.film = Film::Nobody;
        self.now.loads = Loads::NotNow;
        self.look();
    }

    fn private_session_ends(&mut self) {
        self.now.loads = Loads::Yes;
        self.look();
    }
}

/// #1753: what an episode takes over is still looked for after a private session.
#[test]
fn a_private_session_only_puts_off_the_language_of_the_episode_before() {
    let watched_russian = || {
        let mut player = Player::new("he,heb");
        player.open(&[]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        player.choose(Some(2));
        player
    };
    // There is only the file of the server.
    let mut player = watched_russian();
    player.next("two", &[]);
    player.private_session();
    assert_eq!(player.on(), None);
    player.private_session_ends();
    player.arrive(HEBREW);
    assert_eq!(player.on(), None, "Russian is still to come");
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));
    assert_eq!(player.kept("two"), None);

    // Meanwhile that of Settings, which is there.
    let mut player = watched_russian();
    player.next("three", &[]);
    player.arrive(HEBREW);
    player.private_session();
    assert_eq!(player.on(), Some(1), "the best of what is there");
    player.private_session_ends();
    assert_eq!(
        player.on(),
        Some(1),
        "it stays until the other one is there"
    );
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2));

    // The film's own track of that language, of another kind.
    let mut player = watched_russian();
    player.next("four", &["eng", "rus~"]);
    assert_eq!(player.on(), Some(1), "the full text is still to come");
    player.private_session();
    assert_eq!(player.on(), Some(2), "the best of what is there");
    player.private_session_ends();
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(3));

    // One that is as good stays.
    let mut player = watched_russian();
    player.next("five", &["eng", "rus"]);
    assert_eq!(player.on(), Some(1));
    player.private_session();
    assert_eq!(player.on(), Some(2));
    player.private_session_ends();
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(2), "nothing jumps");

    // What the viewer chooses in the session wins.
    for (choice, on) in [(None, None), (Some(1), Some(1))] {
        let mut player = watched_russian();
        player.next("six", &["eng"]);
        player.private_session();
        player.choose(choice);
        player.private_session_ends();
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), on);
        assert_eq!(player.kept("six"), None);
    }
}

#[test]
fn a_private_session_only_puts_off_the_language_of_settings() {
    let mut player = Player::new("ru,rus");
    player.open(&["eng"]);
    player.private_session();
    assert_eq!(player.on(), Some(1));
    player.private_session_ends();
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(3));
}

#[test]
fn a_film_that_opens_in_a_private_session_takes_nothing_remembered_after_it() {
    let mut player = Player::new("");
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose(Some(2));
    player.now.film = Film::Nobody;
    player.now.loads = Loads::NotNow;
    player.open(&[]);
    player.private_session_ends();
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
}

/// How a film comes to subtitles that nobody chooses in it.
const BY_ITSELF: [&str; 3] = ["remembered", "of the episode before", "off"];

/// A film whose subtitles come on, or stay off, by themselves, before any file has come.
fn film_by_itself(way: &str) -> Player {
    let mut player = Player::new("he,heb");
    player.open(&["eng"]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose((way != "off").then_some(3));
    if way == "of the episode before" {
        player.next("two", &["eng"]);
    } else {
        player.open(&["eng"]);
    }
    player
}

impl Player {
    /// Retry in a private session: the engine gets the files that were there, one after another.
    fn load_again_with(&mut self, files: &[(i32, &str)]) {
        let listing = Some(self.listing());
        self.now.opening += 1;
        self.now.again = true;
        self.now.waiting = files.iter().map(|file| file.0).collect();
        self.load(&["eng"], listing);
        for file in files {
            self.now.waiting.remove(0);
            self.arrive(*file);
        }
    }
}

/// #1753: none of these was chosen in this playback, so only the playback itself can tell.
#[test]
fn what_came_on_by_itself_is_on_again_when_the_film_loads_again_in_a_private_session() {
    for way in BY_ITSELF {
        let mut player = film_by_itself(way);
        let on = (way != "off").then_some(3);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), on, "{way}");
        let kept = player.kept("two");
        player.private_session();
        assert_eq!(player.on(), on, "{way}");
        // More than once, and also after the session: the film stays one of nobody.
        for _ in 0..2 {
            player.load_again_with(&[HEBREW, RUSSIAN]);
            assert_eq!(player.on(), on, "{way}");
            let hebrew = Action::Select(Some(2));
            assert!(!player.sent.contains(&hebrew), "{way}: no other meanwhile");
        }
        player.private_session_ends();
        player.load_again_with(&[]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), on, "{way}");
        assert_eq!(player.kept("two"), kept, "nobody chose it");
        // Another one that the viewer opens has nothing of it.
        player.now.again = false;
        player.open(&["eng"]);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(2), "{way}");
    }
}

#[test]
fn a_file_that_was_on_its_way_before_the_session_comes_on_after_it_also_when_the_film_loads_again()
{
    for way in ["remembered", "of the episode before"] {
        let mut player = film_by_itself(way);
        player.arrive(HEBREW);
        assert_eq!(player.on(), Some(1), "{way}: Russian is still to come");
        player.private_session();
        assert_eq!(player.on(), Some(2), "{way}: that of Settings is there");
        player.load_again_with(&[HEBREW]);
        assert_eq!(player.on(), Some(2), "{way}");
        player.private_session_ends();
        player.arrive(RUSSIAN);
        assert_eq!(player.on(), Some(3), "{way}");
    }
}

#[test]
fn a_choice_in_the_private_session_wins_over_what_came_on_by_itself() {
    for way in BY_ITSELF {
        let mut player = film_by_itself(way);
        player.arrive(HEBREW);
        player.arrive(RUSSIAN);
        player.private_session();
        player.choose(Some(2));
        player.load_again_with(&[HEBREW, RUSSIAN]);
        assert_eq!(player.on(), Some(2), "{way}");
    }
}

#[test]
fn a_remembered_delay_is_there_again_when_the_film_loads_again_in_a_private_session() {
    let mut player = Player::new("");
    player.open(&["eng"]);
    player.set_delay(1.5);
    player.look();
    player.open(&["eng"]);
    assert_eq!(player.now.delay, 1.5);
    player.private_session();
    player.load_again_with(&[]);
    assert_eq!(player.now.delay, 1.5);
}

#[test]
fn where_settings_load_nothing_a_remembered_file_keeps_nobody_waiting() {
    let mut player = Player::new("he,heb");
    player.open(&["eng"]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.choose(Some(3));
    player.now.loads = Loads::No;
    player.open(&["eng", "rus"]);
    assert_eq!(player.on(), Some(2));
}

/// Hebrew is that of Settings, and Russian fails at first.
#[test]
fn the_language_of_the_episode_before_comes_back_when_its_file_can_be_read() {
    let mut player = film_by_itself("of the episode before");
    player.fail(&[RUSSIAN.0]);
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(2));
    player.private_session();
    player.private_session_ends();
    player.fail(&[]);
    assert_eq!(player.on(), Some(2), "it is still on its way");
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(3));
}

#[test]
fn the_choice_on_the_page_goes_before_a_remembered_one_also_when_both_failed() {
    let english = (5, "eng");
    // Whichever comes first, the subtitles change once.
    for (order, on) in [
        ([RUSSIAN, english], RUSSIAN),
        ([english, RUSSIAN], RUSSIAN),
        ([english, english], english), // Russian fails again
    ] {
        let mut player = Player::new("he,heb");
        player.server = vec![listed(HEBREW, 0), listed(RUSSIAN, 0), listed(english, 0)];
        player.open(&[]);
        player.arrive(english);
        player.choose(Some(1));
        let (index, language) = (RUSSIAN.0, RUSSIAN.1.to_owned());
        player.page(&[], Chosen::Missing { index, language });
        player.fail(&[RUSSIAN.0, english.0]);
        player.arrive(HEBREW);
        assert_eq!(player.on(), Some(1));
        player.sent.clear();
        player.fail(&[]);
        player.arrive(order[0]);
        if order[0] == order[1] {
            player.fail(&[RUSSIAN.0]);
        } else {
            player.arrive(order[1]);
        }
        assert_eq!(player.now.selected_file(), Some(path(on).as_str()));
        assert_eq!(player.sent.len(), 1, "{:?}", player.sent);
    }
}

/// A file added by hand is not there any more, but it was a choice all the same.
#[test]
fn a_file_that_the_viewer_added_ends_what_came_on_by_itself() {
    let mut player = film_by_itself("remembered");
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    player.private_session();
    player.add_file(MINE);
    player.load_again_with(&[HEBREW, RUSSIAN]);
    assert_eq!(player.on(), Some(2), "that of Settings");
}

/// The files that were kept come one after another, and the remembered one is the second.
#[test]
fn of_two_files_in_one_language_the_remembered_one_is_on_again_in_a_private_session() {
    let (first, second) = ((1, "rus"), (2, "rus"));
    let mut player = Player::new("");
    player.server = vec![listed(first, 0), listed(second, 0)];
    player.open(&["eng"]);
    player.arrive(first);
    player.arrive(second);
    player.choose(Some(3));
    player.open(&["eng"]);
    player.arrive(first);
    player.arrive(second);
    player.private_session();
    player.load_again_with(&[first, second]);
    assert_eq!(player.on(), Some(3));
}

/// The languages come in their order, the one that was chosen last before those of Settings.
#[test]
fn the_language_that_was_chosen_last_goes_before_that_of_settings() {
    let mut player = Player::new("he,ru,rus");
    player.open(&["heb"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), Some(1), "Hebrew inside, Russian on the server");
    // Both are on the server, and the Russian one is its first.
    player.server = vec![listed((3, "rus"), 0), listed((4, "heb"), 0)];
    player.film("both");
    player.open(&["rus"]);
    player.arrive((3, "rus"));
    assert_eq!(player.on(), Some(1), "it waits for the Hebrew one");
    player.arrive((4, "heb"));
    assert_eq!(player.on(), Some(3));
    // Without Hebrew that of Settings counts.
    player.server = vec![listed((3, "rus"), 0)];
    player.film("russian");
    player.open(&["eng"]);
    player.arrive((3, "rus"));
    assert_eq!(player.on(), Some(2));
}

/// The list of the server can be late. The film's own track in the second language does not settle it.
#[test]
fn a_list_that_comes_late_can_still_have_the_first_language() {
    let mut player = Player::new("he,ru");
    player.open_with(&["rus"], None);
    player.now.listing = Some(player.listing());
    player.look();
    player.arrive(HEBREW);
    assert_eq!(player.on(), Some(2));
}

/// Off names no language, so nothing of the server comes on.
#[test]
fn after_off_no_file_of_the_server_comes_on() {
    let mut tracks = crate::hand_picked_tracks::HandPickedTracks::default();
    tracks.set_wish(crate::hand_picked_tracks::SubtitleWish::new(
        Some("off"),
        Some("ru"),
    ));
    let mut player = Player::new("");
    player.now.preferred = tracks.languages();
    player.open(&[]);
    player.arrive(HEBREW);
    player.arrive(RUSSIAN);
    assert_eq!(player.on(), None);
}

#[test]
fn a_kept_subtitle_rejected_by_the_engine_falls_back_to_settings() {
    use crate::jellyfin::{SubtitleEdition, SubtitleOrigin};

    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("broken.srt");
    std::fs::write(&source, b"not a subtitle").unwrap();
    let edition = SubtitleEdition {
        account: "profile".into(),
        item: "film".into(),
        edition: "cut".into(),
    };
    let key = edition.key();
    let mut choices = SubtitleChoices::at(folder.path().join("index.json"));
    let (open, _) = choices
        .open_subtitle_edition(&edition, false)
        .unwrap()
        .unwrap();
    let saved = choices
        .store_subtitle(&open, &source, SubtitleOrigin::Added, "", false)
        .unwrap()
        .unwrap();
    assert!(choices.has_stored_subtitle(&key, &saved.id));
    choices.keep_pick(Place::First, &key, Pick::Kept { id: saved.id }, 0);

    let mut player = Player::new("ru");
    player.memory = SubtitleMemory::new(choices);
    player.now.film = known(&key);
    player.now.stored_pending = true;
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    assert_eq!(player.now.selected, Some(1), "wait for the original choice");
    player.now.stored_pending = false;
    player.look();
    assert_eq!(
        player.now.selected,
        Some(2),
        "use the Settings language after the failed load"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn delayed_subtitle_index_leaves_the_poll_free_and_restores_the_choice() {
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let folder = tempfile::tempdir().unwrap();
    let index = folder.path().join("subtitles.json");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&index)
            .status()
            .unwrap()
            .success()
    );
    let picked = json!({"film": {
        "used": time(), "delay": 0, "pick": {"embedded": {"id": 2, "language": "rus"}}
    }});
    let (allow_read, disk) = mpsc::channel();
    let (answered, answer) = mpsc::channel();
    let writer_index = index.clone();
    let writer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let try_open = || {
            OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&writer_index)
        };
        let mut fifo: File = loop {
            match try_open() {
                Ok(fifo) => break fifo,
                Err(error)
                    if error.raw_os_error() == Some(libc::ENXIO) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("Index was never requested: {error}"),
            }
        };
        let _ = disk.recv_timeout(Duration::from_secs(2));
        let text = picked.to_string();
        let replacement = writer_index.with_extension("new");
        fs::write(&replacement, &text).unwrap();
        fs::rename(replacement, writer_index).unwrap();
        answered.send(()).unwrap();
        fifo.write_all(text.as_bytes()).unwrap();
    });

    let mut player = Player::new("");
    player.memory.choices = SubtitleChoices::at(index.clone());
    player.memory.choices.use_background_storage();
    player.open(&["eng", "rus"]);
    let returned_before_disk = answer.try_recv().is_err();
    allow_read.send(()).ok();
    writer.join().unwrap();
    assert!(
        returned_before_disk,
        "subtitle poll waited for the index to answer"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while player.now.selected != Some(2) && Instant::now() < deadline {
        player.look();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(player.now.selected, Some(2));

    let replacement = index.with_extension("updated");
    fs::write(
        &replacement,
        json!({"film": {"used": time(), "delay": 0, "pick": {"off": {}}}}).to_string(),
    )
    .unwrap();
    fs::rename(replacement, index).unwrap();
    let updated = |player: &Player| {
        player
            .memory
            .remembered(&player.now.film)
            .is_some_and(|choice| choice.pick == Some(Pick::Off))
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while !updated(&player) && Instant::now() < deadline {
        player.look();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        updated(&player),
        "the cached choice did not refresh after a write"
    );
}

#[test]
fn r2_a_silent_store_gives_settings_a_turn_without_restoring_a_late_choice() {
    use std::sync::mpsc;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    let folder = tempfile::tempdir().unwrap();
    let index = folder.path().join("subtitles.json");
    std::fs::write(
        &index,
        json!({"film": {"used": time(), "delay": 0, "pick": {"off": {}}}}).to_string(),
    )
    .unwrap();
    let mut player = Player::new("rus");
    player.memory.choices = SubtitleChoices::at(index);
    player.memory.choices.use_background_storage();
    let (release, blocked) = mpsc::channel();
    player.memory.choices.on_storage_worker(move |_| {
        let _ = blocked.recv_timeout(Duration::from_secs(8));
    });
    player.open(&["eng"]);
    player.arrive(RUSSIAN);
    let deadline = Instant::now() + Duration::from_secs(3);
    while player.now.selected != Some(2) && Instant::now() < deadline {
        player.look();
        sleep(Duration::from_millis(10));
    }
    assert_eq!(
        player.now.selected,
        Some(2),
        "settings while storage is silent"
    );
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while player.memory.remembered(&player.now.film).is_none() && Instant::now() < deadline {
        player.look();
        sleep(Duration::from_millis(10));
    }
    assert_eq!(player.now.selected, Some(2), "late data must not take over");
    assert_eq!(
        player.memory.remembered(&player.now.film).unwrap().pick,
        Some(Pick::Off)
    );
}

#[test]
fn r2_an_explicit_pick_survives_shutdown_before_the_engine_replies() {
    let folder = tempfile::tempdir().unwrap();
    let index = folder.path().join("subtitles.json");
    let mut player = Player::new("");
    player.memory.choices = SubtitleChoices::at(index.clone());
    player.memory.choices.use_background_storage();
    player.open(&["eng", "rus"]);
    player.at_once = false;
    player.choose(Some(2));
    assert_eq!(player.now.selected, Some(1));
    player.memory.settle_for_shutdown(Some(&player.now));
    player
        .memory
        .choices
        .finish_background_storage()
        .unwrap()
        .join()
        .unwrap();
    let reopened = SubtitleChoices::at(index);
    assert_eq!(
        reopened.choice("film").and_then(|choice| choice.pick),
        embedded(2, "rus")
    );
}
