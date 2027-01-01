//! What a server hears of the places of an Apple TV (#2046). It writes them down as Jellyfin does.
use super::*;

const STOPPED: &str = "/Sessions/Playing/Stopped";
const PLACE: &str = "POST /UserItems/";
const SECOND: u64 = 10_000_000;

/// For a stop it has rules of its own near the start and the end, and takes the time of the request.
pub(super) fn write(line: &str, sent: &[u8], titles: &mut [Value]) -> Option<Value> {
    let sent: Value = serde_json::from_slice(sent).ok()?;
    if line.contains(STOPPED) {
        let title = titles.iter_mut().find(|it| it["Id"] == sent["ItemId"])?;
        let ticks = sent["PositionTicks"].as_u64().unwrap();
        let played = ticks >= 5400 * SECOND;
        let kept = if played || ticks < 300 * SECOND {
            0
        } else {
            ticks
        };
        title["UserData"]["PlaybackPositionTicks"] = kept.into();
        title["UserData"]["Played"] = (played || title["UserData"]["Played"] == true).into();
        if played || kept > 0 {
            title["UserData"]["LastPlayedDate"] = "2099-01-01T00:00:00Z".into();
        }
        return Some(json!({}));
    }
    let item = line.split("/UserItems/").nth(1)?;
    let title = titles.iter_mut().find(|it| it["Id"] == item[..32])?;
    for (key, value) in sent.as_object()? {
        title["UserData"][key] = value.clone();
    }
    Some(json!({}))
}

struct Tv {
    server: Server,
    folder: tempfile::TempDir,
    app: Phone,
}

impl Tv {
    /// `shares`: what the viewer has chosen in its account menu.
    fn new(shares: bool) -> Self {
        let server = Server::start(films(), untouched());
        let folder = tempfile::tempdir().unwrap();
        let (app, reply) = Phone::new(&server, folder.path(), &[1, 3], false);
        assert_eq!(reply["sync"], false, "off until somebody wants it");
        if shares {
            let reply = app.ask(json!({"action":"consent","enabled":true}));
            assert_eq!(reply["sync"], true);
        }
        app.browse("jellyfin.movies");
        Self {
            server,
            folder,
            app,
        }
    }

    fn opens(&self) -> Value {
        let film = self.app.goes_on(FILM, 0.0);
        assert!(film["place"].is_string(), "{film}");
        film["place"].clone()
    }

    fn sample(&self, place: &Value, at: f64, playing: bool, stopped: bool) -> Value {
        self.app.ask(
            json!({"action":"observe","stream":place,"position":at,"duration":6000.0,
            "playing":playing,"stopped":stopped,"finished":false}),
        )
    }

    /// It plays up to `at` and is paused there.
    fn pauses(&self, place: &Value, at: f64) -> Value {
        self.sample(place, at - 1.0, true, false);
        self.sample(place, at, false, false)
    }

    fn there(&self) -> u64 {
        let titles = self.server.titles.lock().unwrap();
        let ticks = titles[0]["UserData"]["PlaybackPositionTicks"].as_u64();
        ticks.unwrap_or(0) / SECOND
    }

    /// Another device went on with the film.
    fn elsewhere(&self, seconds: u64) {
        let film = row(1, FILM, "Low Tide", "Movie");
        self.server.titles.lock().unwrap()[0] = begun(film, seconds, "2100-01-01T00:00:00Z");
    }

    fn fails(&self, questions: &[&str]) {
        *self.server.busy.lock().unwrap() = questions.iter().map(|it| it.to_string()).collect();
    }

    fn comes_back(&self) {
        let reply = self.app.ask(json!({"action":"shareplaces"}));
        assert!(reply["error"].is_null(), "{reply}");
    }

    /// How often the server was asked to write a place.
    fn writes(&self) -> usize {
        let told = self.server.told();
        told.iter().filter(|line| line.contains(PLACE)).count()
    }

    fn user_data(&self, key: &str) -> Value {
        self.server.titles.lock().unwrap()[0]["UserData"][key].clone()
    }
}

#[test]
fn the_server_hears_of_every_pause_and_of_the_stop() {
    let tv = Tv::new(true);
    let film = tv.opens();
    assert_eq!(tv.pauses(&film, 1200.0)["reported"], true);
    assert_eq!(tv.there(), 1200);
    // What this device wrote itself is no other device.
    assert_eq!(tv.pauses(&film, 1500.0)["reported"], true);
    assert_eq!(tv.there(), 1500);
    tv.sample(&film, 1600.0, true, false);
    tv.sample(&film, 1700.0, false, true);
    assert_eq!(tv.there(), 1700);

    let again = tv.opens();
    tv.sample(&again, 1800.0, true, false);
    tv.app.ask(
        json!({"action":"observe","stream":again,"position":6000.0,"duration":6000.0,
        "playing":false,"stopped":true,"finished":true}),
    );
    assert_eq!(tv.user_data("Played"), true);
    assert_ne!(tv.user_data("LastPlayedDate"), "2099-01-01T00:00:00Z");

    // Seen once more, from the start. For a stop there the server would clear the place.
    let film = tv.opens();
    tv.pauses(&film, 240.0);
    assert_eq!((tv.there(), tv.user_data("Played")), (240, json!(true)));
}

#[test]
fn what_the_viewer_said_about_a_film_stays() {
    let tv = Tv::new(true);
    {
        let mut titles = tv.server.titles.lock().unwrap();
        titles[0]["UserData"] = json!({"PlaybackPositionTicks":0,"Played":true,"IsFavorite":true,
            "PlayCount":3,"LastPlayedDate":"2020-01-01T00:00:00Z"});
    }
    let film = tv.opens();
    tv.pauses(&film, 1200.0);
    tv.pauses(&film, 1500.0);
    assert_eq!(tv.there(), 1500);
    let said = ["Played", "IsFavorite", "PlayCount"].map(|key| tv.user_data(key));
    assert_eq!(said, [json!(true), json!(true), json!(3)]);
}

#[test]
fn only_a_film_that_is_closed_in_its_credits_is_up_to_the_server() {
    let tv = Tv::new(true);
    let film = tv.opens();
    assert_eq!(tv.pauses(&film, 5520.0)["reported"], true);
    let state = || (tv.there(), tv.user_data("Played") == true);
    assert_eq!(state(), (5520, false), "a pause is a pause");
    // The app leaves the screen, and the film opens again.
    tv.sample(&film, 5530.0, true, false);
    tv.app.ask(
        json!({"action":"observe","stream":film,"position":5540.0,"duration":6000.0,
        "playing":false,"stopped":true,"finished":false,"away":true}),
    );
    assert_eq!(state(), (5540, false));
    let film = tv.opens();
    tv.pauses(&film, 5600.0);
    assert_eq!(state(), (5600, false));
    // Closed at the very place of the pause.
    assert_eq!(tv.sample(&film, 5600.0, false, true)["reported"], true);
    assert_eq!(state(), (0, true));
}

#[test]
fn a_late_report_has_the_time_of_the_viewing() {
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.fails(&[PLACE]);
    tv.pauses(&film, 1200.0);
    let watched = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::thread::sleep(Duration::from_millis(3100));
    tv.fails(&[]);
    tv.comes_back();
    let date = tv.user_data("LastPlayedDate");
    let date = crate::project_health::parse_utc_timestamp(date.as_str().unwrap()).unwrap();
    assert!(watched.abs_diff(date) <= 1, "{watched} {date}");
}

#[test]
fn a_clock_that_is_ahead_dates_nothing_into_the_future() {
    let tv = Tv::new(true);
    let film = tv.opens();
    *tv.server.date.lock().unwrap() = Some("Thu, 01 Jan 2026 12:00:00 GMT".into());
    tv.pauses(&film, 1200.0);
    let date = tv.user_data("LastPlayedDate").as_str().unwrap().to_owned();
    assert!(date.starts_with("2026-01-01T1"), "{date}");
    assert!(*date <= *"2026-01-01T12:00:00Z", "{date}");
}

#[test]
fn only_the_time_is_told_again_when_the_place_is_there() {
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.sample(&film, 5700.0, true, false);
    tv.fails(&[PLACE]);
    assert_eq!(tv.sample(&film, 5700.0, false, true)["reported"], true);
    let late = json!("2099-01-01T00:00:00Z");
    assert_eq!(tv.user_data("LastPlayedDate"), late);
    tv.fails(&[]);
    tv.comes_back();
    assert_ne!(tv.user_data("LastPlayedDate"), late);
    let told = tv.server.told();
    let stops = told.iter().filter(|line| line.contains(STOPPED));
    assert_eq!(stops.count(), 1);
}

#[test]
fn a_film_goes_on_on_a_phone_that_has_an_older_place_of_its_own() {
    let tv = Tv::new(true);
    let folder = tempfile::tempdir().unwrap();
    let (phone, _) = Phone::new(&tv.server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 600.0, true, false);
    assert_eq!(phone.plays(FILM)["start"], 600.0);
    std::thread::sleep(Duration::from_millis(1100)); // places are dated by the second

    let film = tv.opens();
    tv.pauses(&film, 2400.0);
    phone.browse("jellyfin.movies");
    assert_eq!(phone.plays(FILM)["start"], 2400.0);
}

#[test]
fn nobody_hears_of_a_private_session_or_without_the_setting() {
    let tv = Tv::new(false);
    let film = tv.opens();
    tv.pauses(&film, 1200.0);
    tv.sample(&film, 1300.0, false, true);
    tv.comes_back();
    assert_eq!(tv.server.told(), Vec::<String>::new());

    let tv = Tv::new(true);
    tv.app.shows(tv.folder.path(), &[1, 3], true);
    tv.app.browse("jellyfin.movies");
    let film = tv.app.goes_on(FILM, 0.0);
    assert!(film["stream"].is_string() && film["place"].is_null());
    tv.pauses(&json!("okptv://made-up"), 1200.0);
    tv.comes_back();
    assert_eq!(tv.server.told(), Vec::<String>::new());
}

#[test]
fn a_look_back_is_not_told() {
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.pauses(&film, 3000.0);
    tv.sample(&film, 3000.0, false, true);
    let film = tv.opens();
    tv.pauses(&film, 400.0);
    tv.sample(&film, 401.0, false, true);
    assert_eq!(tv.there(), 3000);
}

#[test]
fn a_place_that_did_not_get_through_is_told_again() {
    for failing in [PLACE, "/UserData", "/PlaybackInfo"] {
        let tv = Tv::new(true);
        let film = tv.opens();
        tv.fails(&[failing]);
        let reply = tv.pauses(&film, 1200.0);
        assert_eq!(reply["saved"], true, "{failing}: {reply}");
        assert_eq!(reply["reported"], false);
        assert!(reply["error"].is_null(), "{reply}");
        assert_eq!(tv.there(), 0);
        tv.comes_back(); // and it is still away
        assert_eq!(tv.there(), 0);
        tv.fails(&[]);
        tv.comes_back();
        assert_eq!(tv.there(), 1200, "{failing}");

        // With the next one, and only the last one.
        tv.fails(&[failing]);
        tv.pauses(&film, 1500.0);
        tv.pauses(&film, 1600.0);
        tv.fails(&[]);
        let before = tv.writes();
        tv.pauses(&film, 1700.0);
        assert_eq!((tv.there(), tv.writes() - before), (1700, 1));

        // Closed while it is away, and opened again.
        tv.fails(&[failing]);
        tv.sample(&film, 1800.0, false, true);
        tv.fails(&[]);
        let film = tv.app.goes_on(FILM, 0.0);
        assert_eq!((film["start"].as_f64(), tv.there()), (Some(1800.0), 1800));
    }
}

#[test]
fn an_answer_that_was_lost_is_no_other_device() {
    {
        let lost = PLACE;
        let tv = Tv::new(true);
        let film = tv.opens();
        tv.server.silent.lock().unwrap().push(lost.into());
        assert_eq!(tv.pauses(&film, 1200.0)["reported"], false, "{lost}");
        assert_eq!(tv.there(), 1200);
        tv.server.silent.lock().unwrap().clear();
        tv.comes_back();
        assert_eq!(tv.writes(), 1, "{lost}: it was there already");
        assert_eq!(tv.pauses(&film, 1500.0)["reported"], true, "{lost}");
        assert_eq!(tv.there(), 1500);

        // Another place is on its way by the time the server answers again.
        tv.server.silent.lock().unwrap().push(lost.into());
        tv.pauses(&film, 1600.0);
        tv.server.silent.lock().unwrap().clear();
        assert_eq!(tv.pauses(&film, 1700.0)["reported"], true, "{lost}");
        assert_eq!(tv.there(), 1700);
    }
    // The same for the end, which has a way of its own.
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.sample(&film, 5700.0, true, false);
    tv.server.silent.lock().unwrap().push(STOPPED.into());
    tv.sample(&film, 5700.0, false, true);
    tv.server.silent.lock().unwrap().clear();
    tv.comes_back();
    assert_eq!(tv.user_data("Played"), true);
    assert_ne!(tv.user_data("LastPlayedDate"), "2099-01-01T00:00:00Z");
    let stops = tv.server.told();
    assert_eq!(
        stops.iter().filter(|line| line.contains(STOPPED)).count(),
        1
    );
}

#[test]
fn a_place_of_another_device_is_not_replaced() {
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.pauses(&film, 1200.0);
    tv.elsewhere(4000);
    assert_eq!(tv.pauses(&film, 1500.0)["reported"], false);
    tv.sample(&film, 1600.0, false, true);
    tv.comes_back();
    assert_eq!(tv.there(), 4000);
    assert_eq!(tv.app.goes_on(FILM, 0.0)["start"], 4000.0);

    // It waited while the other one went on.
    let tv = Tv::new(true);
    let film = tv.opens();
    tv.fails(&[PLACE]);
    tv.pauses(&film, 1200.0);
    tv.elsewhere(4000);
    tv.fails(&[]);
    tv.comes_back();
    assert_eq!(tv.there(), 4000);
}

#[test]
fn what_waits_is_dropped_with_the_consent_and_with_the_account() {
    for leaves in [
        json!({"action":"consent","enabled":false}),
        json!({"action":"logout"}),
    ] {
        let tv = Tv::new(true);
        let film = tv.opens();
        tv.fails(&[PLACE]);
        tv.pauses(&film, 1200.0);
        tv.fails(&[]);
        let before = tv.writes();
        let is_logout = leaves["action"] == "logout";
        tv.app.ask(leaves);
        if is_logout {
            tv.app.ask(
                json!({"action":"login","server":tv.server.address,"username":"a","password":"b"}),
            );
            tv.app.shows(tv.folder.path(), &[1, 3], false);
        }
        tv.app.ask(json!({"action":"consent","enabled":true}));
        tv.comes_back();
        assert_eq!((tv.there(), tv.writes()), (0, before));
    }
}
