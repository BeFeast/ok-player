//! The rows of Home on a phone (#2027).
use super::*;

const NEXT: u128 = 32;
const LATER: u128 = 33;
const SHOW: u128 = 300;
const OTHER_SHOW: u128 = 301;

/// The server goes on after the last episode it knows to be seen.
pub(super) fn next_up<'a>(titles: impl Iterator<Item = &'a Value>) -> Vec<Value> {
    let mut episodes: Vec<_> = titles.filter(|row| row["Type"] == "Episode").collect();
    episodes.sort_by_key(|row| (row["SeriesId"].as_str(), row["IndexNumber"].as_u64()));
    let follows = |pair: &[&Value]| {
        pair[0]["SeriesId"] == pair[1]["SeriesId"]
            && pair[0]["UserData"]["Played"] == true
            && pair[1]["UserData"]["Played"] != true
    };
    let pairs = episodes.windows(2).filter(|pair| follows(pair));
    pairs.map(|pair| pair[1].clone()).collect()
}

pub(super) fn from_episode(line: &str, titles: &[Value]) -> Vec<Value> {
    let Some(start) = line.split("startItemId=").nth(1) else {
        return episodes::of_show(line, titles);
    };
    let at = titles.iter().position(|row| row["Id"] == start[..32]);
    let Some(at) = at else { return Vec::new() };
    let show = &titles[at]["SeriesId"];
    let rows = titles[at..].iter().filter(|row| row["SeriesId"] == *show);
    rows.take(2).cloned().collect()
}

pub(super) fn sort(line: &str, rows: &mut Vec<Value>) {
    if line.contains("includeItemTypes=Movie&") {
        rows.retain(|row| row["Type"] == "Movie");
    }
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    if line.contains("sortBy=DateCreated") {
        rows.sort_by_key(|row| std::cmp::Reverse(text(&row["DateCreated"])));
    } else if line.contains("sortBy=DatePlayed") {
        rows.sort_by_key(|row| std::cmp::Reverse(text(&row["UserData"]["LastPlayedDate"])));
    }
}

fn came(mut title: Value, day: u32) -> Value {
    title["DateCreated"] = format!("2026-12-{day:02}T00:00:00.0000000Z").into();
    title
}

pub(super) fn episode(n: u128, show: u128, number: u32, name: &str) -> Value {
    let mut row = came(row(3, n, name, "Episode"), number);
    row["SeriesId"] = hex(show).into();
    row["SeriesName"] = format!("Show {show}").into();
    row["SeriesPrimaryImageTag"] = "cover".into();
    row["ParentIndexNumber"] = 1.into();
    row["IndexNumber"] = number.into();
    row
}

fn watched(mut title: Value, date: &str) -> Value {
    title["UserData"] = json!({"PlaybackPositionTicks":0,"LastPlayedDate":date,"Played":true});
    title
}

fn show() -> Vec<Value> {
    vec![
        episode(EPISODE, SHOW, 1, "One"),
        episode(NEXT, SHOW, 2, "Two"),
        episode(LATER, SHOW, 3, "Three"),
    ]
}

/// It plays and is over.
fn finishes(phone: &Phone, item: u128) {
    let opened = phone.plays(item);
    phone.watches(&opened["place"], 5990.0, false, false);
    phone.watches(&opened["place"], 6000.0, true, true);
}

#[test]
fn home_names_its_rows_and_an_older_phone_sees_nothing_new() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    let home = phone.browse("home");
    let roles = home["items"].as_array().unwrap().iter();
    let roles: Vec<_> = roles.map(|row| row["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["continue", "next", "recent", "suggested"]);
    for row in home["items"].as_array().unwrap() {
        let page = phone.browse(row["id"].as_str().unwrap());
        assert!(page["items"].is_array(), "{page}");
    }
    let top = phone.answer(&json!({"browse":{}}));
    assert_eq!(titles(&top), ["Continue watching", "Movies", "TV shows"]);
}

#[test]
fn the_next_episode_follows_what_was_seen_on_this_device_and_elsewhere() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = show();
    there.push(watched(
        episode(51, OTHER_SHOW, 1, "First"),
        "2026-01-01T00:00:00Z",
    ));
    there.push(episode(52, OTHER_SHOW, 2, "Second"));
    let server = Server::start(films(), there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(titles(&phone.browse("jellyfin.next")), ["Second"]);

    // The server never hears of this one.
    phone.browse("jellyfin.shows");
    finishes(&phone, EPISODE);
    let next = phone.browse("jellyfin.next");
    assert_eq!(titles(&next), ["Two", "Second"]);
    assert_eq!(next["items"][0]["subtitle"], "Show 300 · S1 E2");
    assert!(phone.plays(NEXT)["stream"].is_string(), "a tap opens it");

    // The last one was seen here, and the server still offers it.
    finishes(&phone, 52);
    assert_eq!(titles(&phone.browse("jellyfin.next")), ["Two"]);

    // Somebody went on farther on another device.
    for at in [0, 1] {
        let mut titles = server.titles.lock().unwrap();
        titles[at] = watched(titles[at].clone(), "2026-01-01T00:00:00Z");
    }
    assert_eq!(titles(&phone.browse("jellyfin.next")), ["Three"]);
    assert_eq!(server.told(), Vec::<String>::new());
}

#[test]
fn an_episode_that_was_begun_is_gone_on_with_and_nothing_follows_it_yet() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), show());
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.shows");
    finishes(&phone, EPISODE);
    phone.browse("jellyfin.next");
    let opened = phone.plays(NEXT);
    phone.watches(&opened["place"], 600.0, true, false);
    assert_eq!(titles(&phone.browse("jellyfin.continue")), ["Two"]);
    assert!(titles(&phone.browse("jellyfin.next")).is_empty());
}

#[test]
fn a_list_of_films_and_episodes_says_which_is_which() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = vec![row(1, FILM, "Low Tide", "Movie")];
    there.extend(show());
    let server = Server::start(films(), there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 600.0, true, false);
    phone.browse("jellyfin.recent");
    let episode = phone.plays(LATER);
    phone.watches(&episode["place"], 600.0, true, false);

    let going_on = phone.browse("jellyfin.continue");
    let mut roles: Vec<_> = going_on["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["title"].as_str(), item["role"].as_str()))
        .collect();
    roles.sort();
    assert_eq!(
        roles,
        [
            (Some("Low Tide"), Some("movie")),
            (Some("Three"), Some("episode"))
        ]
    );
}

#[test]
fn what_is_new_is_one_card_for_a_show_and_leaves_out_what_was_begun() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = vec![
        came(row(1, FILM, "Low Tide", "Movie"), 20),
        came(row(1, OTHER_FILM, "High Tide", "Movie"), 1),
        came(row(2, 21, "Lecture", "Movie"), 10),
    ];
    there.extend(show());
    let mut libraries = films();
    libraries.push(root(2, "Lectures", "movies"));
    libraries.push(root(7, "Collections", "boxsets"));
    let server = Server::start(libraries, there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 2, 3, 7], false);
    let new = phone.browse("jellyfin.recent");
    assert_eq!(titles(&new), ["Low Tide", "Lecture", "Three", "High Tide"]);
    assert_eq!(new["layout"], "posters");
    let cover = format!("/v1/artwork?id=jellyfin.{}", hex(SHOW));
    assert_eq!(new["items"][2]["artwork"], cover, "the show, not a still");

    let film = phone.plays(FILM);
    phone.watches(&film["place"], 600.0, true, false);
    let new = phone.browse("jellyfin.recent");
    assert_eq!(titles(&new), ["Lecture", "Three", "High Tide"]);

    // One that was not chosen is not in any row.
    phone.shows(folder.path(), &[1, 3], false);
    assert_eq!(
        titles(&phone.browse("jellyfin.recent")),
        ["Three", "High Tide"]
    );

    // The phone of a computer has the main films and the shows on its first screen.
    phone.ask(
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    let (player, token) = Player::with_library(&phone.client);
    let list = player.get("/v1/browse?node=jellyfin.recent", &token).json();
    assert_eq!(titles(&list), ["Low Tide", "Three", "High Tide"]);
}

#[test]
fn films_like_the_last_one_are_suggested_and_a_seen_one_is_not() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = untouched();
    there.push(row(1, 13, "Ebb", "Movie"));
    there.push(row(2, 21, "Lecture", "Movie"));
    let mut libraries = films();
    libraries.push(root(2, "Lectures", "movies"));
    let server = Server::start(libraries, there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    let none = phone.browse("jellyfin.suggested");
    assert!(titles(&none).is_empty(), "nothing was watched");

    phone.browse("jellyfin.movies");
    finishes(&phone, FILM);
    let like = phone.browse("jellyfin.suggested");
    assert_eq!(like["title"], "Because you watched Low Tide");
    assert_eq!(
        titles(&like),
        ["High Tide", "Ebb"],
        "not of a library that is not shown"
    );

    server.titles.lock().unwrap()[1] = watched(
        row(1, OTHER_FILM, "High Tide", "Movie"),
        "2020-01-01T00:00:00Z",
    );
    assert_eq!(titles(&phone.browse("jellyfin.suggested")), ["Ebb"]);
}

#[test]
fn a_private_session_tells_nothing_of_what_was_watched_on_home() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = untouched();
    there[0] = came(watched(there[0].clone(), "2026-01-01T00:00:00Z"), 2);
    there.push(watched(
        episode(EPISODE, SHOW, 1, "One"),
        "2026-01-01T00:00:00Z",
    ));
    there.push(episode(NEXT, SHOW, 2, "Two"));
    let server = Server::start(films(), there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(titles(&phone.browse("jellyfin.next")), ["Two"]);
    assert_eq!(titles(&phone.browse("jellyfin.suggested")), ["High Tide"]);

    phone.shows(folder.path(), &[1, 3], true);
    for node in ["jellyfin.continue", "jellyfin.next", "jellyfin.suggested"] {
        let page = phone.browse(node);
        assert!(titles(&page).is_empty(), "{page}");
        assert!(!page.to_string().contains("Low Tide"), "{page}");
    }
    let new = phone.browse("jellyfin.recent");
    assert!(titles(&new).contains(&"Low Tide"));
    assert!(new["items"][0]["progress"].is_null(), "{new}");
}

#[test]
fn a_refused_library_leaves_a_gap_and_the_only_one_says_why() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = untouched();
    there.extend(show());
    let server = Server::start(films(), there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    *server.refused.lock().unwrap() = vec![format!("parentId={}", hex(3))];
    assert_eq!(
        titles(&phone.browse("jellyfin.recent")),
        ["Low Tide", "High Tide"]
    );
    let next = phone.browse("jellyfin.next");
    assert_eq!(next["error"]["code"], "unavailable", "{next}");
}

/// The page of a film on the phone says what it is about (#2027).
#[test]
fn a_title_brings_all_of_its_description_up_to_a_limit() {
    let folder = tempfile::tempdir().unwrap();
    let mut there = untouched();
    there[0]["Overview"] = " A ferry and a storm. ".into();
    there[1]["Overview"] = "ж".repeat(5000).into();
    there.push(row(1, 13, "Ebb", "Movie"));
    let whole = format!("{} The end.", "ж".repeat(3900));
    there.push(row(1, 14, "Flow", "Movie"));
    there[3]["Overview"] = whole.clone().into();
    let server = Server::start(films(), there);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    let list = phone.browse("jellyfin.movies");
    assert_eq!(list["items"][0]["overview"], "A ferry and a storm.");
    let long = list["items"][1]["overview"].as_str().unwrap();
    assert_eq!((long.chars().count(), long.ends_with('…')), (4001, true));
    assert!(list["items"][2].get("overview").is_none());
    assert_eq!(list["items"][3]["overview"], whole);
}
