//! What the pages of a connected library show, and in which order. The Overview says what is new
//! at home; a library of films or shows says what fits the time there is. A title is named once on
//! a page, in the first shelf that wants it, and a show has one card.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

/// How long a title counts as new.
pub const NEW_FOR_DAYS: u64 = 30;
/// So many cards of one library are on the Overview.
const NEW_CARDS: usize = 4;
const DAY: u64 = 24 * 60 * 60;
/// The longest film of the first shelf, and of the second one, in minutes.
const SHORT: u64 = 105;
const OVER_SHORT: u64 = SHORT + 1;
const MIDDLE: u64 = 135;

/// A named row of titles. Each has `why`, the reason it is here, when there is one to tell.
#[derive(Clone, Debug, PartialEq)]
pub struct LibraryShelf {
    pub title: &'static str,
    /// The library that the name of the row opens.
    pub library: Option<String>,
    /// One title to go on with, shown larger than the others.
    pub leads: bool,
    pub rows: Vec<Value>,
}

impl LibraryShelf {
    fn new(title: &'static str, rows: Vec<Value>) -> Self {
        Self {
            title,
            library: None,
            leads: false,
            rows,
        }
    }
}

/// The video of a row: a folder lists it inside its entry, a shelf lists it bare.
fn video(row: &Value) -> &Value {
    Some(&row["video"])
        .filter(|video| video.is_object())
        .unwrap_or(row)
}

/// The show that an episode belongs to.
pub fn show_of(row: &Value) -> Option<&str> {
    let video = video(row);
    [
        &video["show"],
        &video["seriesPoster"]["id"],
        &video["seriesID"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .filter(|_| video["kind"] == "Episode")
}

/// What makes two rows the same title: an episode is its show, a copy of a film is that film.
fn title_key(row: &Value) -> Option<&str> {
    show_of(row)
        .or_else(|| video(row)["movieKey"].as_str())
        .or_else(|| row["id"].as_str())
}

/// Seconds to the end of a title that was begun.
fn left(row: &Value) -> Option<f64> {
    let video = video(row);
    let (length, place) = (video["duration"].as_f64()?, video["position"].as_f64()?);
    let part = place / length;
    (video["played"] != true && length > 0.0 && place > 1.0 && (0.01..0.96).contains(&part))
        .then_some(length - place)
}

fn minutes(seconds: f64) -> u64 {
    (seconds / 60.0).round() as u64
}

/// "1 h 26 min", and "1 min" for what is shorter.
fn span(minutes: u64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, rest) => format!("{} min", rest.max(1)),
        (hours, 0) => format!("{hours} h"),
        (hours, rest) => format!("{hours} h {rest} min"),
    }
}

fn because(row: &Value, why: impl IntoIterator<Item = Option<String>>) -> Value {
    let mut row = row.clone();
    let why: Vec<_> = why.into_iter().flatten().collect();
    if !why.is_empty() {
        row["why"] = why.join(" · ").into();
    }
    row
}

/// "S1 E3".
fn number(row: &Value) -> Option<String> {
    let video = video(row);
    let (season, episode) = (video["season"].as_u64()?, video["episode"].as_u64()?);
    Some(format!("S{season} E{episode}"))
}

fn added(row: &Value) -> u64 {
    row["added"].as_u64().unwrap_or(0)
}

fn added_when(row: &Value, now: u64) -> String {
    match now.saturating_sub(added(row)) / DAY {
        0 => "Added today".to_owned(),
        1 => "Added yesterday".to_owned(),
        days => format!("Added {days} days ago"),
    }
}

/// "31 Dec, 21-44" and "Take 01" of "31 Dec, 21-44 - Take 01 (Vertical)": one recording has several
/// takes, and a take can have an upright copy.
fn take(title: &str) -> (&str, Option<&str>) {
    let (recording, take) = match title.find(" - Take") {
        Some(at) if at > 0 => (&title[..at], Some(&title[at + 3..])),
        _ => (title, None),
    };
    (
        recording.trim(),
        take.map(|take| take.split(" (").next().unwrap_or(take).trim()),
    )
}

fn upright(row: &Value) -> bool {
    video(row)["title"]
        .as_str()
        .is_some_and(|title| title.to_lowercase().contains("(vertical)"))
}

fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

/// The rows of each group, the groups in the order their first row has.
fn grouped<'a>(
    rows: impl IntoIterator<Item = &'a Value>,
    key: impl Fn(&'a Value) -> Option<&'a str>,
) -> Vec<(&'a str, Vec<&'a Value>)> {
    let mut places = HashMap::new();
    let mut groups: Vec<(&str, Vec<&Value>)> = Vec::new();
    for row in rows {
        let Some(key) = key(row) else { continue };
        let at = *places.entry(key).or_insert_with(|| {
            groups.push((key, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(row);
    }
    groups
}

/// What a library has on the Overview, and how its row is called.
const KINDS: [(&str, &str); 4] = [
    ("films", "New films"),
    ("shows", "New episodes"),
    ("videos", "Your own videos"),
    ("albums", "New albums"),
];

/// How many titles are new in each library, by its id, for the list of libraries. They are counted
/// like the cards of the Overview: a show and a recording once.
pub fn new_titles(fresh: &[Value], private: bool, now: u64) -> HashMap<String, usize> {
    let since = now.saturating_sub(NEW_FOR_DAYS * DAY);
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut counts = HashMap::new();
    for row in fresh.iter().filter(|row| added(row) >= since) {
        let begun = !private && (left(row).is_some() || video(row)["played"] == true);
        let (Some(library), false) = (row["library"].as_str(), begun) else {
            continue;
        };
        let title = match row["shelf"].as_str() {
            Some("videos") => video(row)["title"].as_str().map(|title| take(title).0),
            _ => title_key(row),
        };
        if title.is_some_and(|title| seen.insert((library, title))) {
            *counts.entry(library.to_owned()).or_insert(0) += 1;
        }
    }
    counts
}

/// The Overview: the last film or episode that was begun, then what came to each library.
///
/// `continuing` has the latest first. `fresh` are the rows of the request `fresh`, each with its
/// `library`, the `shelf` that library has here and the time it was `added`. A private session shows
/// no trace of what was watched.
pub fn overview(
    continuing: &[Value],
    fresh: &[Value],
    private: bool,
    now: u64,
) -> Vec<LibraryShelf> {
    let since = now.saturating_sub(NEW_FOR_DAYS * DAY);
    let mut shelves = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let begun = continuing.iter().filter(|_| !private);
    let lead = begun
        .filter(|row| matches!(video(row)["kind"].as_str(), Some("Movie" | "Episode")))
        .find_map(|row| Some((row, left(row)?)));
    if let Some((row, left)) = lead {
        seen.extend(title_key(row));
        let time = format!("{} left", span(minutes(left)));
        let mut shelf = LibraryShelf::new(
            "Pick up where you left off",
            vec![because(row, [number(row), Some(time)])],
        );
        shelf.leads = true;
        shelves.push(shelf);
    }
    let begun: HashSet<&str> = continuing
        .iter()
        .filter(|_| !private)
        .filter_map(title_key)
        .collect();
    for (name, title) in KINDS {
        let mut rows: Vec<&Value> = fresh
            .iter()
            .filter(|row| row["shelf"] == name && added(row) >= since)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(added(row)));
        let unseen = |row: &&&Value| private || video(row)["played"] != true;
        let cards: Vec<Value> = match name {
            "shows" => grouped(rows.iter().filter(unseen).copied(), show_of)
                .into_iter()
                .filter(|(show, _)| seen.insert(show))
                .filter_map(|(_, episodes)| {
                    // A new show starts with its first episode, and not with the newest one.
                    let order = |row: &&&Value| {
                        let of = |key: &str| video(row)[key].as_u64().unwrap_or(u64::MAX);
                        (of("season"), of("episode"))
                    };
                    let first = episodes.iter().min_by_key(order)?;
                    let many = plural(episodes.len(), "new episode");
                    Some(because(first, [Some(many)]))
                })
                .take(NEW_CARDS)
                .collect(),
            "videos" => grouped(rows, |row| {
                video(row)["title"].as_str().map(|title| take(title).0)
            })
            .into_iter()
            .map(|(recording, files)| own_video(recording, &files))
            .take(NEW_CARDS)
            .collect(),
            _ => rows
                .iter()
                .filter(|row| name == "albums" || left(row).is_none() && unseen(row))
                .filter(|row| {
                    title_key(row).is_some_and(|key| !begun.contains(key) && seen.insert(key))
                })
                .map(|row| because(row, [Some(added_when(row, now))]))
                .take(NEW_CARDS)
                .collect(),
        };
        let library = cards.first().and_then(|row| row["library"].as_str());
        let library = library.map(str::to_owned);
        if !cards.is_empty() {
            let mut shelf = LibraryShelf::new(title, cards);
            shelf.library = library;
            shelves.push(shelf);
        }
    }
    shelves
}

/// One recording as one card. Its takes come with it as `parts`, without their upright copies.
fn own_video(recording: &str, files: &[&Value]) -> Value {
    let wide = files.iter().filter(|row| !upright(row));
    let wide: Vec<&Value> = wide.copied().collect();
    let parts = if wide.is_empty() { files } else { &wide[..] };
    let takes: HashSet<&str> = files
        .iter()
        .copied()
        .filter_map(|row| take(video(row)["title"].as_str()?).1)
        .collect();
    let count = (files.len() > 1).then(|| plural(files.len(), "file"));
    let takes = (!takes.is_empty()).then(|| plural(takes.len(), "take"));
    let mut card = because(parts[0], [takes, count]);
    card["name"] = recording.into();
    if parts.len() > 1 {
        card["parts"] = json!(
            parts
                .iter()
                .map(|row| json!({"id":row["id"], "title":video(row)["title"]}))
                .collect::<Vec<_>>()
        );
    }
    card
}

/// A library of films by the time they take: first what was begun, the one that ends soonest first,
/// then what was not seen, the best rated first. Every film of the library is somewhere.
///
/// `continuing` has the places that are kept on this computer, which the library does not know.
pub fn films(entries: &[Value], continuing: &[Value], private: bool) -> Vec<LibraryShelf> {
    let places: HashMap<&str, &Value> = continuing
        .iter()
        .filter(|_| !private)
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    let mut films: Vec<Value> = Vec::new();
    let mut others = Vec::new();
    for entry in entries {
        if entry["folder"] == true || video(entry)["kind"] != "Movie" {
            others.push(entry.clone());
            continue;
        }
        let mut film = entry.clone();
        if let Some(kept) = entry["id"].as_str().and_then(|id| places.get(id)) {
            let inner = film["video"].is_object();
            let video = if inner { &mut film["video"] } else { &mut film };
            for key in ["position", "progress", "duration", "edition"] {
                if !kept[key].is_null() {
                    video[key] = kept[key].clone();
                }
            }
            video["played"] = false.into();
        }
        films.push(film);
    }
    let rating = |row: &Value| video(row)["rating"].as_f64().unwrap_or(0.0);
    // The best first; equals keep the order of the library.
    films.sort_by(|a, b| rating(b).total_cmp(&rating(a)));
    let mut begun: Vec<(f64, &Value)> = films
        .iter()
        .filter(|_| !private)
        .filter_map(|row| Some((left(row)?, row)))
        .collect();
    begun.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut seen: HashSet<String> = HashSet::new();
    let mut once = |row: &Value| title_key(row).is_some_and(|key| seen.insert(key.to_owned()));
    let begun: Vec<Value> = begun
        .into_iter()
        .filter(|(_, row)| once(row))
        .map(|(left, row)| because(row, [Some(format!("{} left", span(minutes(left))))]))
        .collect();
    let (mut short, mut middle, mut long, mut unknown, mut watched) =
        (vec![], vec![], vec![], vec![], vec![]);
    for row in &films {
        if !once(row) {
            continue;
        }
        let length = video(row)["duration"].as_f64().map_or(0, minutes);
        let stars = Some(rating(row))
            .filter(|rating| *rating > 0.0)
            .map(|rating| format!("★ {rating:.1}"));
        let row = because(row, [stars, (length > 0).then(|| span(length))]);
        if !private && video(&row)["played"] == true {
            watched.push(row);
        } else {
            match length {
                0 => unknown.push(row),
                1..=SHORT => short.push(row),
                OVER_SHORT..=MIDDLE => middle.push(row),
                _ => long.push(row),
            }
        }
    }
    [
        ("Finish what you started", begun),
        ("Under 1 h 45 min", short),
        ("About two hours", middle),
        ("A long evening", long),
        ("Length unknown", unknown),
        ("Watched", watched),
        ("More in this library", others),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .map(|(title, rows)| LibraryShelf::new(title, rows))
    .collect()
}

/// A library of shows: one episode of each show that is being watched, the last one watched first,
/// then the other shows. `next` are episodes that follow one that was finished.
pub fn shows(
    entries: &[Value],
    continuing: &[Value],
    next: &[Value],
    private: bool,
) -> Vec<LibraryShelf> {
    let here: HashSet<&str> = entries
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    let mut watching: Vec<&Value> = continuing
        .iter()
        .chain(next)
        .filter(|row| !private && show_of(row).is_some_and(|show| here.contains(show)))
        .collect();
    watching.sort_by_key(|row| std::cmp::Reverse(row["lastPlayed"].as_u64()));
    let mut seen = HashSet::new();
    let episodes: Vec<Value> = watching
        .into_iter()
        .filter(|row| show_of(row).is_some_and(|show| seen.insert(show)))
        .map(|row| match left(row) {
            Some(left) => {
                let time = format!("{} left", span(minutes(left)));
                because(row, [number(row), Some(time)])
            }
            None => because(row, [number(row).map(|number| format!("Next: {number}"))]),
        })
        .collect();
    let others = entries
        .iter()
        .filter(|row| !row["id"].as_str().is_some_and(|id| seen.contains(id)))
        .cloned()
        .collect();
    [("One episode", episodes), ("All shows", others)]
        .into_iter()
        .filter(|(_, rows): &(_, Vec<Value>)| !rows.is_empty())
        .map(|(title, rows)| LibraryShelf::new(title, rows))
        .collect()
}

/// A library of albums by their length, then the artists that are listed without one.
pub fn albums(entries: &[Value]) -> Vec<LibraryShelf> {
    let (mut short, mut hour, mut long, mut unknown, mut artists, mut others) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    for entry in entries {
        let length = entry["duration"].as_f64().map_or(0, minutes);
        let shelf = match (entry["kind"].as_str(), length) {
            (Some("MusicArtist"), _) => &mut artists,
            (Some("MusicAlbum"), 0) => &mut unknown,
            (Some("MusicAlbum"), 1..=19) => &mut short,
            (Some("MusicAlbum"), 20..=60) => &mut hour,
            (Some("MusicAlbum"), _) => &mut long,
            _ => &mut others,
        };
        shelf.push(entry.clone());
    }
    [
        ("Under 20 min", short),
        ("Under an hour", hour),
        ("Over an hour", long),
        ("Length unknown", unknown),
        ("Artists", artists),
        ("More in this library", others),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .map(|(title, rows)| LibraryShelf::new(title, rows))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn albums_are_ordered_by_their_length_and_keep_the_order_of_the_library() {
        let album =
            |id: &str, minutes: u64| json!({"id":id,"kind":"MusicAlbum","duration":minutes * 60});
        let entries = [
            album("b", 61),
            album("a", 60),
            album("c", 19),
            album("d", 20),
            album("e", 0),
            json!({"id":"f","kind":"MusicArtist"}),
        ];
        let shelves = albums(&entries);
        let told: Vec<(&str, String)> = shelves
            .iter()
            .map(|shelf| {
                let ids = shelf.rows.iter().map(|row| row["id"].as_str().unwrap());
                (shelf.title, ids.collect::<String>())
            })
            .collect();
        let want = [
            ("Under 20 min", "c"),
            ("Under an hour", "ad"),
            ("Over an hour", "b"),
            ("Length unknown", "e"),
            ("Artists", "f"),
        ];
        assert_eq!(told, want.map(|(title, ids)| (title, ids.to_owned())));
    }

    #[test]
    fn a_library_counts_a_new_show_and_a_recording_once() {
        let own = |title: &str| json!({"kind":"Video","title":title});
        let rows = [
            fresh("shows", "s1", 2, json!({"kind":"Episode","show":"s"})),
            fresh("shows", "s2", 2, json!({"kind":"Episode","show":"s"})),
            fresh("videos", "v1", 2, own("31 Dec - Take 01")),
            fresh("videos", "v2", 2, own("31 Dec - Take 02 (Vertical)")),
            fresh("films", "f1", 2, json!({"played":true})),
            fresh("films", "f2", 40, json!({})),
        ];
        let count = |private| {
            let counts = new_titles(&rows, private, NOW);
            ["shows", "videos", "films"].map(|name| counts.get(&format!("lib-{name}")).copied())
        };
        assert_eq!(count(false), [Some(1), Some(1), None]);
        assert_eq!(count(true), [Some(1), Some(1), Some(1)]);
    }

    const NOW: u64 = 1_800_000_000;

    fn fresh(shelf: &str, id: &str, days: u64, more: Value) -> Value {
        let mut row = json!({"id":id,"title":id,"kind":"Movie","shelf":shelf,
            "library":format!("lib-{shelf}"),"added":NOW - days * DAY});
        for (key, value) in more.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn film(id: &str, minutes: u64, place: u64, rating: f64) -> Value {
        json!({"id":id,"title":id,"folder":false,"kind":"Movie","video":{"id":id,"title":id,
            "kind":"Movie","duration":minutes * 60,"position":place * 60,"rating":rating}})
    }

    fn episode(id: &str, show: &str, number: u64, place: u64, played: u64) -> Value {
        json!({"id":id,"title":id,"kind":"Episode","show":show,"season":1,"episode":number,
            "duration":3000,"position":place,"lastPlayed":played})
    }

    fn told(shelves: &[LibraryShelf]) -> Vec<(&str, Vec<(&str, &str)>)> {
        shelves
            .iter()
            .map(|shelf| {
                let rows = shelf.rows.iter();
                let rows = rows.map(|row| {
                    let why = row["why"].as_str().unwrap_or("");
                    (row["id"].as_str().unwrap(), why)
                });
                (shelf.title, rows.collect())
            })
            .collect()
    }

    #[test]
    fn the_overview_has_one_begun_title_and_what_is_new_in_each_library() {
        let continuing = [
            json!({"id":"clip","kind":"Video","duration":600,"position":300}),
            episode("b2", "beauty", 2, 1800, 9),
            json!({"id":"dune","kind":"Movie","duration":6000,"position":3000}),
        ];
        let show = |number: u64, show: &str, played: bool| json!({"kind":"Episode","show":show,"season":1,"episode":number,"played":played});
        let own = |title: &str| json!({"kind":"Video","title":title});
        let rows = [
            fresh("films", "old", 31, json!({})),
            fresh("films", "f2", 1, json!({})),
            fresh("films", "f1", 0, json!({"movieKey":"one"})),
            fresh("films", "copy", 3, json!({"movieKey":"one"})),
            fresh("films", "dune", 2, json!({})),
            fresh("films", "seen", 2, json!({"played":true})),
            fresh("shows", "s8", 2, show(8, "sherlock", false)),
            fresh("shows", "s5", 2, show(5, "sherlock", false)),
            fresh("shows", "s4", 2, show(4, "sherlock", true)),
            fresh("shows", "b9", 2, show(9, "beauty", false)),
            fresh("videos", "v1", 2, own("31 Dec, 21-44 - Take 01 (Vertical)")),
            fresh("videos", "v2", 2, own("31 Dec, 21-44 - Take 01")),
            fresh("videos", "v3", 2, own("31 Dec, 21-44 - Take 02")),
            fresh("videos", "v4", 5, own("Cat")),
            fresh(
                "albums",
                "a1",
                7,
                json!({"kind":"MusicAlbum","folder":true}),
            ),
        ];
        let shelves = overview(&continuing, &rows, false, NOW);
        assert_eq!(
            told(&shelves),
            [
                // A show that leads the page has no second card among the new episodes.
                (
                    "Pick up where you left off",
                    vec![("b2", "S1 E2 · 20 min left")]
                ),
                (
                    "New films",
                    vec![("f1", "Added today"), ("f2", "Added yesterday")]
                ),
                ("New episodes", vec![("s5", "2 new episodes")]),
                (
                    "Your own videos",
                    vec![("v2", "2 takes · 3 files"), ("v4", "")]
                ),
                ("New albums", vec![("a1", "Added 7 days ago")]),
            ]
        );
        assert!(shelves[0].leads && !shelves[1].leads);
        assert_eq!(shelves[1].library.as_deref(), Some("lib-films"));
        let recording = &shelves[3].rows[0];
        assert_eq!(recording["name"], "31 Dec, 21-44");
        let parts: Vec<_> = recording["parts"].as_array().unwrap().iter().collect();
        assert_eq!(parts.len(), 2, "the upright copy is no take of its own");
    }

    #[test]
    fn the_overview_shows_four_cards_of_a_library_and_no_trace_in_a_private_session() {
        let mut rows: Vec<_> = (0..6)
            .map(|n| fresh("films", &format!("f{n}"), n, json!({})))
            .collect();
        rows[0]["played"] = true.into();
        let begun = [json!({"id":"f1","kind":"Movie","duration":6000,"position":3000})];
        let ids = |private| {
            let shelves = overview(&begun, &rows, private, NOW);
            let titles: Vec<_> = shelves.iter().map(|shelf| shelf.title).collect();
            let rows = shelves.last().unwrap().rows.iter();
            let rows: Vec<_> = rows
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect();
            (titles, rows)
        };
        let words = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            ids(false),
            (
                vec!["Pick up where you left off", "New films"],
                words(&["f2", "f3", "f4", "f5"])
            )
        );
        assert_eq!(
            ids(true),
            (vec!["New films"], words(&["f0", "f1", "f2", "f3"]))
        );
    }

    #[test]
    fn films_are_ordered_by_the_time_they_take() {
        let mut seen = film("seen", 100, 0, 9.0);
        seen["video"]["played"] = true.into();
        let entries = [
            film("half", 100, 40, 1.0),
            film("nearly", 200, 190, 1.0),
            film("s105", 105, 0, 6.0),
            film("best", 90, 0, 8.0),
            film("m106", 106, 0, 5.0),
            film("m135", 135, 0, 7.0),
            film("l136", 136, 0, 7.0),
            film("here", 120, 0, 7.0),
            film("blank", 0, 0, 0.0),
            seen,
            json!({"id":"set","folder":true,"kind":"BoxSet"}),
        ];
        // This one was begun on this computer, and the server does not know.
        let kept = [json!({"id":"here","kind":"Movie","duration":7200,"position":5400})];
        let shelves = films(&entries, &kept, false);
        assert_eq!(
            told(&shelves),
            [
                (
                    "Finish what you started",
                    vec![
                        ("nearly", "10 min left"),
                        ("here", "30 min left"),
                        ("half", "1 h left")
                    ]
                ),
                (
                    "Under 1 h 45 min",
                    vec![
                        ("best", "★ 8.0 · 1 h 30 min"),
                        ("s105", "★ 6.0 · 1 h 45 min")
                    ]
                ),
                (
                    "About two hours",
                    vec![
                        ("m135", "★ 7.0 · 2 h 15 min"),
                        ("m106", "★ 5.0 · 1 h 46 min")
                    ]
                ),
                ("A long evening", vec![("l136", "★ 7.0 · 2 h 16 min")]),
                ("Length unknown", vec![("blank", "")]),
                ("Watched", vec![("seen", "★ 9.0 · 1 h 40 min")]),
                ("More in this library", vec![("set", "")]),
            ]
        );
        let private = films(&entries, &kept, true);
        assert!(
            private
                .iter()
                .all(|shelf| !["Finish what you started", "Watched"].contains(&shelf.title))
        );
        let count = |shelves: &[LibraryShelf]| shelves.iter().map(|s| s.rows.len()).sum::<usize>();
        assert_eq!(
            (count(&shelves), count(&private)),
            (entries.len(), entries.len())
        );
    }

    #[test]
    fn a_show_that_is_watched_has_one_episode_and_no_other_card() {
        let show = |id: &str| json!({"id":id,"title":id,"kind":"Series","folder":true});
        let entries = [show("beauty"), show("fargo"), show("office")];
        let continuing = [
            episode("b2", "beauty", 2, 1800, 9),
            episode("b7", "beauty", 7, 600, 5),
            episode("x1", "elsewhere", 1, 600, 4),
        ];
        let next = [episode("f2", "fargo", 2, 0, 12)];
        assert_eq!(
            told(&shows(&entries, &continuing, &next, false)),
            [
                (
                    "One episode",
                    vec![("f2", "Next: S1 E2"), ("b2", "S1 E2 · 20 min left")]
                ),
                ("All shows", vec![("office", "")]),
            ]
        );
        assert_eq!(
            told(&shows(&entries, &continuing, &next, true)),
            [(
                "All shows",
                vec![("beauty", ""), ("fargo", ""), ("office", "")]
            )]
        );
    }
}
