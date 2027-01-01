//! What is in a hidden folder is not on a shelf (#1741). The server answers by what it is asked, in
//! any order and several at once, so that one answer can be late.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Condvar, Mutex};

const LIBRARY: u128 = 0xa1;
const SHOWS: u128 = 0xa2;
const COLLECTIONS: u128 = 0xa4;
/// Where the two are stored. The server lists these directories too, in one that it does not list.
const FILMS_DISK: u128 = 0xb1;
const SHOWS_DISK: u128 = 0xb2;
const DISKS: u128 = 0xb0;
/// `Trips` has `Beach`, which is marked, and that has three more inside each other.
const TRIPS: u128 = 0x10;
const BEACH: u128 = 0x11;
const DEEP: u128 = 0x14;
const LETTER: u128 = 0x15;
const SHOW: u128 = 0x20;
const SEASON: u128 = 0x21;
const HIDDEN_SEASON: u128 = 0x22;
const HIDDEN_SHOW: u128 = 0x23;

const OPEN_FILM: u128 = 0x100;
const HIDDEN_FILM: u128 = 0x101;
const LETTER_FILM: u128 = 0x102;
const WATCHED: u128 = 0x200;
const HIDDEN_NEXT: u128 = 0x201;

fn hex(n: u128) -> String {
    format!("{n:032x}")
}

/// What the server does with the question for its folders.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Answers,
    Fails,
    Unavailable,
    /// It does not know this question.
    Missing,
    /// It says that there are more, and has no more.
    Breaks,
    Garbles,
    /// It has one folder twice, more folders than it says, or something else among them.
    Repeats,
    Exceeds,
    Strange,
    /// The reply is too long with more than 100 folders.
    Swells,
    Waits,
}

struct World {
    folders: Mutex<Vec<Value>>,
    films: Mutex<Vec<Value>>,
    episodes: Mutex<Vec<Value>>,
    list: Mutex<List>,
    changed: Condvar,
    log: Mutex<Vec<String>>,
    /// So many lists are on their way, with the folders as they were then.
    told: AtomicUsize,
    stop: AtomicBool,
    collections_adult: AtomicBool,
}

struct Fake {
    url: String,
    world: Arc<World>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.world.stop.store(true, Ordering::SeqCst);
        self.lists(List::Answers);
    }
}

fn folder(n: u128, parent: u128, name: &str) -> Value {
    json!({"Id":hex(n),"ParentId":hex(parent),"Name":name,"Type":"Folder","IsFolder":true})
}

fn film(n: u128, parent: u128) -> Value {
    json!({"Id":hex(n),"ParentId":hex(parent),"Name":format!("Film {n:x}"),"Type":"Movie",
        "RunTimeTicks":72_000_000_000u64,"ImageTags":{"Primary":"cover"},
        "UserData":{"PlaybackPositionTicks":31_200_000_000u64,"Played":false,
            "LastPlayedDate":"2026-01-01T00:00:00Z"}})
}

fn episode(n: u128, season: u128, series: u128, played: bool) -> Value {
    let date = if played {
        json!("2026-01-02T00:00:00Z")
    } else {
        Value::Null
    };
    json!({"Id":hex(n),"ParentId":hex(season),"SeasonId":hex(season),"SeriesId":hex(series),
        "SeriesName":"A Show","Name":format!("Episode {n:x}"),"Type":"Episode",
        "RunTimeTicks":72_000_000_000u64,"ImageTags":{"Primary":"still"},
        "UserData":{"PlaybackPositionTicks":0,"Played":played,"LastPlayedDate":date}})
}

fn marked(mut folder: Value) -> Value {
    folder["Tags"] = json!(["Adult"]);
    folder
}

impl Fake {
    fn new() -> Self {
        let mut folders = vec![
            folder(FILMS_DISK, DISKS, "films"),
            folder(SHOWS_DISK, DISKS, "shows"),
            folder(TRIPS, FILMS_DISK, "Trips"),
            marked(folder(BEACH, TRIPS, "Beach")),
            folder(0x12, BEACH, "One"),
            folder(0x13, 0x12, "Two"),
            folder(DEEP, 0x13, "Three"),
            folder(LETTER, FILMS_DISK, "X"),
        ];
        for (n, parent, kind) in [
            (SHOW, SHOWS_DISK, "Series"),
            (SEASON, SHOW, "Season"),
            (HIDDEN_SEASON, SHOW, "Season"),
            (HIDDEN_SHOW, BEACH, "Series"),
        ] {
            let mut row = folder(n, parent, "Show");
            row["Type"] = kind.into();
            if n == HIDDEN_SEASON {
                row = marked(row);
            }
            folders.push(row);
        }
        let films = vec![
            film(OPEN_FILM, TRIPS),
            film(HIDDEN_FILM, DEEP),
            film(LETTER_FILM, LETTER),
        ];
        let episodes = vec![
            episode(WATCHED, SEASON, SHOW, true),
            episode(HIDDEN_NEXT, HIDDEN_SEASON, SHOW, false),
        ];
        let world = Arc::new(World {
            folders: Mutex::new(folders),
            films: Mutex::new(films),
            episodes: Mutex::new(episodes),
            list: Mutex::new(List::Answers),
            changed: Condvar::new(),
            log: Mutex::default(),
            told: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            collections_adult: AtomicBool::new(false),
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::clone(&world);
        thread::spawn(move || {
            while !served.stop.load(Ordering::SeqCst) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let world = Arc::clone(&served);
                thread::spawn(move || world.answer(stream));
            }
        });
        Self { url, world }
    }

    fn lists(&self, list: List) {
        *self.world.list.lock().unwrap() = list;
        self.world.changed.notify_all();
    }

    fn asked(&self, what: &str) -> usize {
        let log = self.world.log.lock().unwrap();
        log.iter().filter(|line| line.contains(what)).count()
    }

    fn mark(&self, n: u128, hidden: bool) {
        for row in self.world.folders.lock().unwrap().iter_mut() {
            if row["Id"] == hex(n) {
                row["Tags"] = if hidden { json!(["Adult"]) } else { json!([]) };
            }
        }
    }

    fn rename(&self, n: u128, name: &str) {
        for row in self.world.folders.lock().unwrap().iter_mut() {
            if row["Id"] == hex(n) {
                row["Name"] = name.into();
            }
        }
    }

    /// So many more, which come before all others.
    fn add_folders(&self, count: u128) {
        let mut folders = self.world.folders.lock().unwrap();
        let more = (0..count).map(|n| folder(0x5000 + n, TRIPS, "Trip"));
        folders.splice(..0, more);
    }

    fn unmark_all(&self) {
        for n in [BEACH, HIDDEN_SEASON] {
            self.mark(n, false);
        }
    }

    /// Signed in, and adult content is off.
    fn client(&self, dir: &tempfile::TempDir) -> Jellyfin {
        let mut client = Jellyfin::default();
        login(&mut client, &self.url);
        policy(&mut client, dir, false, false);
        client
    }
}

fn policy(client: &mut Jellyfin, dir: &tempfile::TempDir, adult: bool, private: bool) {
    let mut asked = json!({"action":"visibility","show_adult":adult,"private_libraries":[],
        "libraries":true,"private_session":private});
    if !private {
        asked["viewing"] = json!({"directory":dir.path()});
    }
    let reply = request(client, asked);
    assert!(reply["error"].is_null(), "{reply}");
}

const FOLDERS: &str = "includeItemTypes=Folder";

impl World {
    fn answer(&self, mut stream: TcpStream) {
        let request = read_request(&stream);
        let path = request.line.split_whitespace().nth(1).unwrap().to_owned();
        let path = path.replace("%2C", ",");
        self.log.lock().unwrap().push(path.clone());
        let (status, body, headers) = self.reply(&path);
        // The client may be gone by now.
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
            body.len()
        )
        .and_then(|()| stream.write_all(&body));
    }

    fn reply(&self, path: &str) -> (u16, Vec<u8>, &'static str) {
        let query = |name: &str| {
            let parts = path.split(['?', '&']);
            let mut values = parts.filter_map(|part| part.strip_prefix(name)?.strip_prefix('='));
            values.next().map(str::to_owned)
        };
        let library = |n: u128, name: &str, kind: &str| json!({"Id":hex(n),"Name":name,"Type":"CollectionFolder","CollectionType":kind});
        let films = || self.films.lock().unwrap().clone();
        let episodes = || self.episodes.lock().unwrap().clone();
        let rows = if path == "/Users/AuthenticateByName" {
            let user = json!({"User":{"Name":"Ada","Id":Uuid::from_u128(33)},
                "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"});
            return (200, user.to_string().into_bytes(), "");
        } else if path == "/Users/Me" {
            let user = json!({"Id":Uuid::from_u128(33),"Policy":{"EnableAllFolders":true}});
            return (200, user.to_string().into_bytes(), "");
        } else if path.starts_with("/UserViews") {
            let mut roots = vec![
                library(LIBRARY, "Films", "movies"),
                library(SHOWS, "Shows", "tvshows"),
            ];
            if self
                .folders
                .lock()
                .unwrap()
                .iter()
                .any(|row| row["Type"] == "MusicAlbum")
            {
                roots.push(library(0xa3, "Music", "music"));
            }
            if self
                .folders
                .lock()
                .unwrap()
                .iter()
                .any(|row| row["ParentId"] == hex(COLLECTIONS))
            {
                let collections = library(COLLECTIONS, "Collections", "boxsets");
                roots.push(if self.collections_adult.load(Ordering::SeqCst) {
                    marked(collections)
                } else {
                    collections
                });
            }
            roots
        } else if path.contains(FOLDERS) {
            let number = |name| query(name).unwrap().parse().unwrap();
            return self.folder_list(
                &query("includeItemTypes").unwrap(),
                number("startIndex"),
                number("limit"),
            );
        } else if let Some((_, item)) = path
            .strip_suffix("/Ancestors")
            .and_then(|path| path.rsplit_once('/'))
        {
            if let Some(delay) = films()
                .iter()
                .find(|r| r["Id"] == item)
                .and_then(|r| r["DelayMs"].as_u64())
            {
                thread::sleep(Duration::from_millis(delay));
            }
            // The library is told in the place of its directory.
            let folders = self.folders.lock().unwrap();
            let mut all = films();
            all.extend(episodes());
            let row = |id: &Value| folders.iter().chain(&all).find(|row| row["Id"] == *id);
            if let Some(code) = row(&json!(item)).and_then(|r| r["AncestorFailure"].as_u64()) {
                return (code as u16, Vec::new(), "");
            }
            let mut chain = Vec::new();
            let mut at = row(&json!(item)).map(|row| &row["ParentId"]);
            while let Some(folder) = at.filter(|id| **id != hex(FILMS_DISK)).and_then(row) {
                chain.push(folder.clone());
                at = Some(&folder["ParentId"]);
            }
            if at.is_some_and(|id| *id == hex(COLLECTIONS)) {
                chain.push(library(COLLECTIONS, "Collections", "boxsets"));
            } else if !row(&json!(item))
                .is_some_and(|row| row["Type"] == "BoxSet" && row["ParentId"].is_null())
            {
                chain.push(library(LIBRARY, "Films", "movies"));
            }
            return (200, Value::Array(chain).to_string().into_bytes(), "");
        } else if path.ends_with("/PlaybackInfo") {
            let source = json!({"MediaSources":[{"Id":"cut","Protocol":"File",
                "SupportsDirectPlay":true,"Container":"mkv","RunTimeTicks":72_000_000_000u64,
                "Size":2_097_155}]});
            return (200, source.to_string().into_bytes(), "");
        } else if path.starts_with("/Videos/") {
            let range = "Content-Range: bytes 0-0/2097155\r\nETag: \"one\"\r\n";
            return (206, vec![0], range);
        } else if path.contains("/Images/") {
            let mut cover = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut cover)
                .encode_image(&image::RgbImage::new(20, 30))
                .unwrap();
            return (200, cover, "Content-Type: image/jpeg\r\n");
        } else if path.starts_with("/UserItems/Resume") {
            // The films are in one library, and nothing is begun in the other.
            let shows = query("parentId") == Some(hex(SHOWS));
            if shows { Vec::new() } else { films() }
        } else if path.starts_with("/Shows/NextUp") || path.contains("/Episodes?") {
            let mut rows = episodes();
            if path.contains("/NextUp") {
                rows.remove(0);
            }
            rows
        } else if path.contains("/Similar") {
            films()
        } else if let Some(ids) = query("ids") {
            let all = films().into_iter().chain(episodes());
            all.filter(|row| ids.contains(row["Id"].as_str().unwrap()))
                .collect()
        } else if query("includeItemTypes").as_deref() == Some("MusicAlbum") {
            self.folders
                .lock()
                .unwrap()
                .iter()
                .filter(|row| row["Type"] == "MusicAlbum")
                .cloned()
                .collect()
        } else if query("includeItemTypes").as_deref() == Some("Series") {
            let folders = self.folders.lock().unwrap();
            folders
                .iter()
                .filter(|row| row["Type"] == "Series")
                .cloned()
                .collect()
        } else if query("sortBy").as_deref() == Some("DatePlayed") {
            let all = films().into_iter().chain(episodes().into_iter().take(1));
            all.filter(|row| row["LocalOnly"] != true).collect()
        } else if path.starts_with("/Items?") && query("recursive").as_deref() == Some("true") {
            films()
        } else if path.starts_with("/Items?") {
            // One folder, as browsing opens it.
            let mut parent = query("parentId").unwrap_or_default();
            if parent == hex(LIBRARY) {
                parent = hex(FILMS_DISK);
            }
            let folders = self.folders.lock().unwrap().clone();
            if let Some(status) = folders
                .iter()
                .find(|row| row["Id"] == parent)
                .and_then(|row| row["MemberFailure"].as_u64())
            {
                return (status as u16, Vec::new(), "");
            }
            if folders
                .iter()
                .any(|row| row["Id"] == parent && row["Throttled"] == true)
            {
                return (429, Vec::new(), "");
            }
            let all = folders.into_iter().chain(films());
            all.filter(|row| {
                row["ParentId"] == parent
                    || row["InSet"] == parent
                    || (parent == hex(FILMS_DISK) && row["AtRoot"] == true)
            })
            .collect()
        } else {
            return (404, Vec::new(), "");
        };
        let start: usize = query("startIndex").map_or(0, |n| n.parse().unwrap());
        let limit: usize = query("limit").map_or(usize::MAX, |n| n.parse().unwrap());
        let page: Vec<_> = rows.iter().skip(start).take(limit).collect();
        let reply = json!({"Items":page,"TotalRecordCount":rows.len(),"StartIndex":start});
        (200, reply.to_string().into_bytes(), "")
    }

    fn folder_list(&self, types: &str, start: usize, limit: usize) -> (u16, Vec<u8>, &'static str) {
        let mut rows: Vec<_> = self
            .folders
            .lock()
            .unwrap()
            .iter()
            .filter(|row| types.split(',').any(|kind| row["Type"] == kind))
            .cloned()
            .collect();
        self.told.fetch_add(1, Ordering::SeqCst);
        let list = self.list.lock().unwrap();
        let list = self
            .changed
            .wait_while(list, |list| *list == List::Waits)
            .unwrap();
        match *list {
            List::Repeats => rows.push(rows[0].clone()),
            List::Strange => rows.push(film(0x999, TRIPS)),
            _ => {}
        }
        let total = match *list {
            List::Breaks => rows.len() + 1,
            List::Exceeds => rows.len() - 1,
            _ => rows.len(),
        };
        match *list {
            List::Fails => (500, Vec::new(), ""),
            List::Unavailable => (503, Vec::new(), ""),
            List::Missing => (404, Vec::new(), ""),
            List::Garbles => (200, br#"{"Items":[{"Name":"Beach"}]"#.to_vec(), ""),
            List::Swells if limit > 100 => (200, vec![b' '; 2 * 1024 * 1024 + 1], ""),
            _ => {
                let page: Vec<_> = rows.iter().skip(start).take(limit).collect();
                let reply = json!({"Items":page,"TotalRecordCount":total});
                (200, reply.to_string().into_bytes(), "")
            }
        }
    }
}

fn folders(client: &mut Jellyfin) -> Value {
    let reply = request(client, json!({"action":"folders"}));
    assert!(reply["error"].is_null(), "{reply}");
    reply
}

/// The reply once the server has answered, or failed to.
fn settled(client: &mut Jellyfin) -> Value {
    let deadline = Instant::now() + SERVER_WAIT;
    loop {
        let reply = folders(client);
        if reply["folders"] != "loading" {
            return reply;
        }
        assert!(Instant::now() < deadline, "the list never came");
        thread::sleep(Duration::from_millis(2));
    }
}

/// The time to ask again has come.
fn time_passes(client: &Jellyfin) {
    let Session::Ready(server) = &client.session else {
        panic!("nobody is signed in");
    };
    server.visibility().unwrap().folders().ask_now();
}

fn shelf(client: &mut Jellyfin, action: &str) -> Value {
    let reply = request(client, json!({"action":action,"browse":true}));
    assert!(reply["error"].is_null(), "{action}: {reply}");
    reply
}

fn shelves(client: &mut Jellyfin) -> Value {
    shelf(client, "resume");
    shelf(client, "recent");
    request(client, json!({"action":"history"}))["home"].clone()
}

fn ids(rows: &Value) -> Vec<u128> {
    let rows = rows.as_array().unwrap_or_else(|| panic!("no rows: {rows}"));
    let mut ids: Vec<_> = rows
        .iter()
        .map(|row| u128::from_str_radix(row["id"].as_str().unwrap(), 16).unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

/// The titles of Home, on whichever of its two shelves they are.
fn on_home(home: &Value) -> Vec<u128> {
    let mut all = ids(&home["continuing"]);
    all.extend(ids(&home["recent"]));
    all.sort_unstable();
    all.dedup();
    all
}

fn plays(client: &mut Jellyfin, n: u128) -> bool {
    request(client, json!({"action":"play","id":hex(n)}))["stream"].is_string()
}

fn has_cover(client: &mut Jellyfin, n: u128) -> bool {
    request(client, json!({"action":"artwork","id":hex(n)}))["image"].is_string()
}

const EVERYTHING: [u128; 3] = [OPEN_FILM, HIDDEN_FILM, LETTER_FILM];
const THE_REST: [u128; 2] = [OPEN_FILM, LETTER_FILM];

#[test]
fn a_video_in_a_hidden_folder_is_on_no_shelf_and_is_not_opened_from_one() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    fake.lists(List::Waits);
    folders(&mut client);
    let before = shelves(&mut client);
    assert!(on_home(&before).is_empty(), "nothing is known yet");
    let history = request(&mut client, json!({"action":"history"}));
    let offered = ids(&history["items"]).contains(&HIDDEN_NEXT);
    assert!(!offered, "the next episode: {history}");
    let movies = shelf(&mut client, "movies");
    assert!(ids(&movies["items"]).is_empty());
    assert!(!plays(&mut client, HIDDEN_FILM));
    assert!(!has_cover(&mut client, HIDDEN_FILM));
    let lookup = request(
        &mut client,
        json!({"action":"play","id":hex(HIDDEN_FILM),"lookup":true}),
    );
    assert!(lookup["stream"].is_null());

    fake.lists(List::Answers);
    let reply = settled(&mut client);
    assert_eq!(on_home(&reply["home"]), THE_REST);
    for hidden in [HIDDEN_FILM, HIDDEN_NEXT] {
        assert!(!plays(&mut client, hidden) && !has_cover(&mut client, hidden));
    }
    assert!(plays(&mut client, OPEN_FILM) && plays(&mut client, LETTER_FILM));
    assert_eq!(
        ids(&request(&mut client, json!({"action":"discover"}))["items"]),
        THE_REST
    );

    // Read again, each says the same by itself.
    for action in ["resume", "recent", "movies"] {
        assert_eq!(
            ids(&shelf(&mut client, action)["items"]),
            THE_REST,
            "{action}"
        );
    }
    let history = request(&mut client, json!({"action":"history"}));
    assert_eq!(ids(&history["items"]), [OPEN_FILM, LETTER_FILM, WATCHED]);
    assert_eq!(on_home(&history["home"]), THE_REST);
    let similar = request(&mut client, json!({"action":"similar","id":hex(OPEN_FILM)}));
    assert_eq!(ids(&similar["items"]), [LETTER_FILM]);
    // Only the explicit lookup needed ancestry while the list was in flight.
    assert_eq!((fake.asked(FOLDERS), fake.asked("/Ancestors")), (1, 1));
}

#[test]
fn a_hidden_season_hides_its_own_episodes_and_a_hidden_show_all_of_them() {
    // The folder of an episode can be one that is not in the list. Its season and show still are.
    let elsewhere = |n, season, show| {
        let mut row = episode(n, season, show, false);
        row["ParentId"] = hex(0x998).into();
        row
    };
    for late in [false, true] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        *fake.world.films.lock().unwrap() = vec![
            elsewhere(0x300, SEASON, SHOW),
            elsewhere(0x301, HIDDEN_SEASON, SHOW),
            elsewhere(0x302, 0x999, HIDDEN_SHOW),
        ];
        let mut client = fake.client(&dir);
        if late {
            let all = shelf(&mut client, "recent");
            assert_eq!(ids(&all["items"]), [0x300, 0x301, 0x302]);
            assert_eq!(on_home(&settled(&mut client)["home"]), [0x300]);
        } else {
            settled(&mut client);
            assert_eq!(ids(&shelf(&mut client, "recent")["items"]), [0x300]);
        }
        assert!(plays(&mut client, 0x300) && !plays(&mut client, 0x301));
    }
}

#[test]
fn the_next_episode_is_not_offered_from_a_hidden_season() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    *fake.world.films.lock().unwrap() = vec![episode(WATCHED, SEASON, SHOW, true)];
    for hidden in [false, true] {
        let mut client = fake.client(&dir);
        if hidden {
            settled(&mut client);
        }
        shelves(&mut client);
        assert!(plays(&mut client, WATCHED));
        let play = request(&mut client, json!({"action":"play","id":hex(WATCHED)}));
        for (at, stopped) in [(7190.0, false), (7200.0, true)] {
            request(
                &mut client,
                json!({"action":"observe","stream":play["stream"],"position":at,
                    "duration":7200.0,"playing":!stopped,"stopped":stopped,"finished":stopped}),
            );
        }
        let offer = request(&mut client, json!({"action":"following","id":hex(WATCHED)}));
        let expected: &[u128] = if hidden { &[] } else { &[HIDDEN_NEXT] };
        assert_eq!(ids(&offer["items"]), expected, "{offer}");
    }
}

#[test]
fn a_phone_gets_nothing_from_a_hidden_folder() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    let shows = |client: &mut Jellyfin| client.remote_search_shows("Show").unwrap().found.len();
    let films = |client: &mut Jellyfin| client.remote_movies(None, 0).unwrap().rows;
    let continues = |client: &mut Jellyfin| client.remote_continue().unwrap().rows;
    assert_eq!((shows(&mut client), films(&mut client).len()), (2, 3));
    assert_eq!(continues(&mut client).len(), 3);
    settled(&mut client);
    let hidden = Uuid::from_u128(HIDDEN_FILM);
    assert!(client.remote_adopt(hidden).is_err(), "it was listed before");
    assert_eq!(shows(&mut client), 1);
    for rows in [films(&mut client), continues(&mut client)] {
        assert_eq!(ids(&Value::Array(rows)), THE_REST);
    }
    assert!(client.remote_adopt(Uuid::from_u128(OPEN_FILM)).is_ok());
}

/// Browsing hides a folder that is named X, and what is in it stays where it was listed.
#[test]
fn the_letter_x_hides_a_folder_from_browsing_and_not_its_films_from_shelves() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    settled(&mut client);
    let library = request(
        &mut client,
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0}),
    );
    assert_eq!(ids(&library["entries"]), [TRIPS]);
    assert!(ids(&shelf(&mut client, "recent")["items"]).contains(&LETTER_FILM));
    // Any other name of the kind hides both, and so does X as a label.
    let mut rename = |name: &str, tag: &str| {
        let mut folders = fake.world.folders.lock().unwrap();
        let row = folders.iter_mut().find(|row| row["Id"] == hex(LETTER));
        let row = row.unwrap();
        (row["Name"], row["Tags"]) = (name.into(), json!([tag]));
        drop(folders);
        time_passes(&client);
        settled(&mut client);
        ids(&shelf(&mut client, "recent")["items"])
    };
    assert_eq!(rename("XXX", ""), [OPEN_FILM]);
    assert_eq!(rename(" x ", ""), THE_REST);
    assert_eq!(rename("X", "x"), [OPEN_FILM]);
    assert_eq!(rename("adult", ""), [OPEN_FILM]);
}

#[test]
fn without_hidden_folders_nothing_changes_and_nothing_more_is_asked() {
    let fake = Fake::new();
    fake.unmark_all();
    let mut seen = Vec::new();
    for asks in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut client = fake.client(&dir);
        fake.world.log.lock().unwrap().clear();
        if asks {
            let reply = settled(&mut client);
            assert_eq!(reply["hiddenSet"], 1);
        }
        let home = shelves(&mut client);
        let movies = shelf(&mut client, "movies");
        if asks {
            let reply = settled(&mut client);
            assert_eq!(reply["hiddenSet"], 1);
        }
        let mut log = fake.world.log.lock().unwrap().clone();
        log.retain(|line| !line.contains(FOLDERS));
        seen.push((home, movies, log));
        assert_eq!(fake.asked(FOLDERS), usize::from(asks));
    }
    assert_eq!(seen[0], seen[1]);
}

#[test]
fn waiting_for_folders_blocks_neither_shelf_requests_nor_shutdown() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Waits);
    let mut client = fake.client(&dir);
    let began = Instant::now();
    assert_eq!(folders(&mut client)["folders"], "loading");
    assert!(on_home(&shelves(&mut client)).is_empty());
    assert!(!plays(&mut client, HIDDEN_FILM));
    assert_eq!(
        folders(&mut client),
        json!({"folders":"loading","hiddenSet":0})
    );
    let deadline = Instant::now() + SERVER_WAIT;
    while fake.asked(FOLDERS) == 0 {
        assert!(Instant::now() < deadline, "it was never asked");
        thread::sleep(Duration::from_millis(1));
    }
    drop(client);
    // The server never answers, and a request gives up after 12 seconds.
    assert!(began.elapsed() < Duration::from_secs(10));
    assert_eq!(fake.asked(FOLDERS), 1);
}

#[test]
fn a_failed_first_list_keeps_shelves_private_until_retry() {
    for list in [
        List::Fails,
        List::Missing,
        List::Breaks,
        List::Garbles,
        List::Repeats,
        List::Exceeds,
        List::Strange,
    ] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        // The fault is on the second page.
        fake.add_folders(500);
        fake.lists(list);
        let mut client = fake.client(&dir);
        let reply = settled(&mut client);
        assert_eq!(
            (&reply["folders"], &reply["home"]),
            (&json!("later"), &Value::Null)
        );
        assert!(
            (1..=31).contains(&reply["again"].as_u64().unwrap()),
            "{reply}"
        );
        assert_eq!(on_home(&shelves(&mut client)), THE_REST);
        assert!(!plays(&mut client, HIDDEN_FILM) && !has_cover(&mut client, HIDDEN_FILM));
        let asked = fake.asked(FOLDERS);
        settled(&mut client);
        assert_eq!(fake.asked(FOLDERS), asked, "not before it is time");

        fake.lists(List::Answers);
        request(&mut client, json!({"action":"folders","retry":true}));
        assert_eq!(on_home(&settled(&mut client)["home"]), THE_REST);
        // The one it has stays good when the next one fails, and a folder can be opened again.
        fake.lists(list);
        time_passes(&client);
        let reply = settled(&mut client);
        assert_eq!(reply["folders"], "later");
        assert_eq!(on_home(&reply["home"]), THE_REST);
        fake.lists(List::Answers);
        fake.unmark_all();
        time_passes(&client);
        settled(&mut client);
        assert_eq!(on_home(&shelves(&mut client)), EVERYTHING);
    }
}

#[test]
fn an_answer_to_an_earlier_policy_hides_nothing() {
    for (adult, private) in [(false, false), (true, false), (false, true)] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        fake.lists(List::Waits);
        let mut client = fake.client(&dir);
        folders(&mut client);
        let deadline = Instant::now() + SERVER_WAIT;
        while fake.world.told.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let Session::Ready(server) = &client.session else {
            panic!("nobody is signed in");
        };
        let earlier = Arc::clone(server.visibility().unwrap().folders());
        // The marks are gone for the next one, and the late answer still has them.
        fake.unmark_all();
        policy(&mut client, &dir, adult, private);
        fake.lists(List::Answers);
        while !earlier.hides_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let reply = settled(&mut client);
        assert_eq!(reply["hiddenSet"], u64::from(!adult));
        assert!(ids(&shelf(&mut client, "recent")["items"]).contains(&HIDDEN_FILM));
        assert!(plays(&mut client, HIDDEN_FILM));
        assert_eq!(fake.asked(FOLDERS), 1 + usize::from(!adult));
    }
}

#[test]
fn recently_added_is_filled_up_once_for_each_new_set() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let films = (0..80).map(|n| film(0x1000 + n, if n < 30 { DEEP } else { TRIPS }));
    *fake.world.films.lock().unwrap() = films.collect();
    fake.lists(List::Waits);
    let mut client = fake.client(&dir);
    folders(&mut client);
    assert_eq!(
        shelf(&mut client, "recent")["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    fake.lists(List::Answers);
    let reply = settled(&mut client);
    assert_eq!(reply["refill"], true);
    assert_eq!(on_home(&reply["home"]).len(), 6);
    // An answer that nobody read is given again, until the shelf is read for this set.
    let again = folders(&mut client);
    assert_eq!(
        (&again["refill"], &again["hiddenSet"]),
        (&json!(true), &reply["hiddenSet"])
    );
    assert_eq!(
        shelf(&mut client, "recent")["items"]
            .as_array()
            .unwrap()
            .len(),
        36
    );
    assert!(folders(&mut client)["refill"].is_null());

    // Nearly everything is hidden now. There is nothing to fill it with, and that is that.
    fake.mark(TRIPS, true);
    time_passes(&client);
    assert_eq!(settled(&mut client)["refill"], true);
    assert_eq!(shelf(&mut client, "recent")["items"], json!([]));
    assert!(folders(&mut client)["refill"].is_null());
}

#[test]
fn what_is_queued_or_was_opened_goes_on() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    shelves(&mut client);
    let queued = request(
        &mut client,
        json!({"action":"enqueue","id":hex(HIDDEN_FILM)}),
    );
    assert_eq!(ids(&queued["queued"]), [HIDDEN_FILM]);
    // It plays, and its folder is Up Next.
    let play = request(
        &mut client,
        json!({"action":"play","id":hex(HIDDEN_FILM),"folder":[hex(HIDDEN_FILM),hex(OPEN_FILM)]}),
    );
    assert!(play["stream"].is_string(), "{play}");
    settled(&mut client);
    assert!(!plays(&mut client, HIDDEN_FILM), "not from its shelf");

    let place = |position: f64| {
        json!({"action":"observe","stream":play["stream"],"position":position,
            "duration":7200.0,"playing":true,"stopped":false,"finished":false})
    };
    for position in [100.0, 110.0] {
        let reply = request(&mut client, place(position));
        assert!(reply["error"].is_null(), "{reply}");
    }
    let next = request(
        &mut client,
        json!({"action":"playqueued","id":hex(HIDDEN_FILM)}),
    );
    assert!(next["stream"].is_string(), "{next}");
    // A film that plays goes on to be found by its id, as a saved queue does.
    let again = request(
        &mut client,
        json!({"action":"play","id":hex(HIDDEN_FILM),"lookup":true,
            "folder":[hex(OPEN_FILM),hex(HIDDEN_FILM)]}),
    );
    assert!(again["stream"].is_string(), "{again}");
    assert_eq!(
        again["playlistStreams"].as_array().map(Vec::len),
        play["playlistStreams"].as_array().map(Vec::len)
    );
}

/// The viewer stands in a folder that gets its mark now. What they see there they can open.
#[test]
fn a_folder_that_is_open_still_opens_its_films() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    settled(&mut client);
    shelves(&mut client);
    for (parent, listed) in [(LIBRARY, TRIPS), (TRIPS, OPEN_FILM)] {
        let page = request(
            &mut client,
            json!({"action":"children","root":hex(LIBRARY),"parent":hex(parent),"offset":0}),
        );
        assert!(ids(&page["entries"]).contains(&listed), "{page}");
    }
    fake.mark(TRIPS, true);
    time_passes(&client);
    let home = settled(&mut client)["home"].clone();
    assert_eq!(on_home(&home), [LETTER_FILM]);
    assert!(plays(&mut client, OPEN_FILM) && has_cover(&mut client, OPEN_FILM));
    assert!(!plays(&mut client, HIDDEN_FILM));
}

#[test]
fn with_adult_content_on_nobody_asks() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    policy(&mut client, &dir, true, false);
    assert_eq!(
        folders(&mut client),
        json!({"folders":"ready","hiddenSet":0})
    );
    assert_eq!(on_home(&shelves(&mut client)), EVERYTHING);
    assert_eq!(fake.asked(FOLDERS), 0);
}

/// Many folders come on several pages, and only all of them count.
#[test]
fn a_long_list_is_read_to_its_end() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.add_folders(1200);
    let mut client = fake.client(&dir);
    settled(&mut client);
    assert_eq!(on_home(&shelves(&mut client)), THE_REST);
    assert_eq!(fake.asked(FOLDERS), 3);
}

/// Nor does a reply that is too long: the same folders are asked for in smaller parts.
#[test]
fn a_reply_that_is_too_long_is_asked_for_in_parts() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.add_folders(100);
    fake.lists(List::Swells);
    let mut client = fake.client(&dir);
    assert_eq!(settled(&mut client)["folders"], "ready");
    assert_eq!(on_home(&shelves(&mut client)), THE_REST);
    let sizes = [500, 250, 125, 62].map(|n| fake.asked(&format!("startIndex=0&limit={n}")));
    assert_eq!((sizes, fake.asked(FOLDERS)), ([1; 4], 5));
}

/// Only a reply that is too long is asked for in parts. Any other failure waits for its time.
#[test]
fn a_server_that_refuses_the_list_is_asked_once() {
    for list in [List::Missing, List::Fails, List::Garbles] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        fake.lists(list);
        let mut client = fake.client(&dir);
        assert_eq!(settled(&mut client)["folders"], "later");
        assert_eq!(fake.asked(FOLDERS), 1);
    }
}

/// The library has a name of its own, and browsing shows it. Its directory on the server may be called
/// anything, and only a label of it counts.
#[test]
fn the_name_of_the_directory_of_a_library_hides_nothing() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.unmark_all();
    fake.rename(FILMS_DISK, "Adult");
    fake.rename(SHOWS_DISK, "xxx");
    let mut client = fake.client(&dir);
    assert_eq!(settled(&mut client)["hiddenSet"], 1);
    assert_eq!(on_home(&shelves(&mut client)), EVERYTHING);
    assert!(plays(&mut client, OPEN_FILM));
    // A folder in it with such a name does.
    fake.rename(TRIPS, "Adult");
    time_passes(&client);
    assert_eq!(on_home(&settled(&mut client)["home"]), [LETTER_FILM]);
    fake.rename(TRIPS, "Trips");
    fake.mark(FILMS_DISK, true);
    time_passes(&client);
    assert_eq!(on_home(&settled(&mut client)["home"]), []);
}

/// The shelves were read while the folder was hidden, and nobody has to read them again.
#[test]
fn a_folder_that_is_no_longer_hidden_gives_its_videos_back() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    // Nobody began this one, so only Recently Added has it.
    let mut fresh = film(0x103, DEEP);
    fresh["UserData"] = json!({"PlaybackPositionTicks":0,"Played":false});
    fake.world.films.lock().unwrap().push(fresh);
    let everything = [OPEN_FILM, HIDDEN_FILM, LETTER_FILM, 0x103];
    let mut client = fake.client(&dir);
    let first = settled(&mut client)["hiddenSet"].clone();
    assert_eq!(on_home(&shelves(&mut client)), THE_REST);
    shelf(&mut client, "movies");
    fake.unmark_all();
    time_passes(&client);
    fake.world.log.lock().unwrap().clear();
    let reply = settled(&mut client);
    assert_ne!(reply["hiddenSet"], first);
    assert_eq!(on_home(&reply["home"]), everything);
    assert!(reply["refill"].is_null(), "it has no gaps");
    let movies = request(&mut client, json!({"action":"discover"}));
    assert_eq!(ids(&movies["items"]), everything);
    assert_eq!(fake.world.log.lock().unwrap().len(), 1, "only the folders");
    assert!(plays(&mut client, HIDDEN_FILM));
}

/// A search learns once what is above a folder. That is over when other folders hide.
#[test]
fn a_search_in_an_open_folder_follows_the_marks_of_the_folders_in_it() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.unmark_all();
    let mut client = fake.client(&dir);
    settled(&mut client);
    let library = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    request(&mut client, library);
    let find = |client: &mut Jellyfin| {
        let found = request(
            client,
            json!({"action":"find","root":hex(LIBRARY),"parent":hex(LIBRARY),"query":"Film"}),
        );
        assert!(found["error"].is_null(), "{found}");
        ids(&found["items"])
    };
    // A folder named X is not itself listed, but a title under it is.
    let everything = EVERYTHING;
    assert_eq!(find(&mut client), everything);
    let asked = fake.asked("/Ancestors");
    assert_eq!(find(&mut client), everything);
    assert_eq!(fake.asked("/Ancestors"), asked, "it is known");
    for (hidden, expected) in [(true, &THE_REST[..]), (false, &everything)] {
        fake.mark(BEACH, hidden);
        time_passes(&client);
        settled(&mut client);
        assert_eq!(find(&mut client), expected);
    }
}

#[test]
fn a_page_that_is_open_still_opens_its_title() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    // A home video and an episode have no page of similar films.
    let mut video = film(0x300, DEEP);
    video["Type"] = "Video".into();
    *fake.world.films.lock().unwrap() = vec![video, film(HIDDEN_FILM, DEEP)];
    fake.unmark_all();
    let mut client = fake.client(&dir);
    settled(&mut client);
    shelves(&mut client);
    for opened in [0x300, HIDDEN_NEXT] {
        let reply = request(&mut client, json!({"action":"opened","id":hex(opened)}));
        assert_eq!(reply, json!({}));
    }
    fake.mark(BEACH, true);
    fake.mark(HIDDEN_SEASON, true);
    time_passes(&client);
    assert_eq!(on_home(&settled(&mut client)["home"]), []);
    for opened in [0x300, HIDDEN_NEXT] {
        assert!(plays(&mut client, opened) && has_cover(&mut client, opened));
        let queued = request(&mut client, json!({"action":"enqueue","id":hex(opened)}));
        assert!(ids(&queued["queued"]).contains(&opened), "{queued}");
    }
    assert!(!plays(&mut client, HIDDEN_FILM), "its page was not open");
    let late = request(
        &mut client,
        json!({"action":"opened","id":hex(HIDDEN_FILM)}),
    );
    assert!(late["error"].is_string());
}

#[test]
fn the_other_films_of_an_actor_are_not_from_a_hidden_folder() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.world.films.lock().unwrap()[0]["People"] =
        json!([{"Type":"Actor","Name":"Ada","Id":hex(0x40)}]);
    fake.lists(List::Waits);
    let mut client = fake.client(&dir);
    shelves(&mut client);
    let play = request(&mut client, json!({"action":"play","id":hex(OPEN_FILM)}));
    let stream = play["stream"].as_str().unwrap();
    let _reader = DirectStream::open(stream).unwrap();
    folders(&mut client);
    let others = || {
        let movies = focus(stream, Some(0)).unwrap()["otherMovies"].clone();
        let titles = movies.as_array().unwrap().iter();
        titles
            .map(|movie| movie["title"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(others(), ["Film 102"]);
    fake.lists(List::Answers);
    settled(&mut client);
    assert_eq!(others(), ["Film 102"]);
    assert_eq!(fake.asked("personIds="), 1);
    // This server always says where a film is, and a real one only when it is asked for that.
    let log = fake.world.log.lock().unwrap();
    let mut films = log.iter().filter(|line| line.contains("personIds="));
    assert!(films.all(|line| line.contains("ParentId")));
}

/// Another policy has a list of its own, so this one is not read to its end.
#[test]
fn an_earlier_list_is_not_read_any_further() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.add_folders(1200);
    fake.lists(List::Waits);
    let mut client = fake.client(&dir);
    folders(&mut client);
    let deadline = Instant::now() + SERVER_WAIT;
    while fake.world.told.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    let Session::Ready(server) = &client.session else {
        panic!("nobody is signed in");
    };
    let earlier = Arc::clone(server.visibility().unwrap().folders());
    policy(&mut client, &dir, true, false);
    fake.lists(List::Answers);
    while earlier.progress() == Progress::Loading {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(fake.asked(FOLDERS), 1);
    assert!(!earlier.hides_some());
}

#[test]
fn first_empty_folder_list_releases_home_without_another_shelf_request() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.unmark_all();
    fake.lists(List::Waits);
    let mut client = fake.client(&dir);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,
        "check_folders":true,"show_adult":false,"private_libraries":[],
        "viewing":{"directory":dir.path()}}),
    );
    assert!(on_home(&shelves(&mut client)).is_empty());
    assert_eq!(folders(&mut client)["folders"], "loading");
    fake.lists(List::Answers);
    let reply = settled(&mut client);
    assert_eq!(on_home(&reply["home"]), EVERYTHING);
    assert!(reply["refill"].is_null());
    assert_eq!(fake.asked(FOLDERS), 1);
}

#[test]
fn lookup_checks_one_title_while_the_list_is_pending_and_after_it_arrives() {
    for pending in [true, false] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        let mut client = fake.client(&dir);
        if pending {
            fake.lists(List::Waits);
            folders(&mut client);
        } else {
            settled(&mut client);
        }
        let lookup = |client: &mut Jellyfin, n| {
            request(
                client,
                json!({
                    "action":"play","lookup":true,"id":hex(n)
                }),
            )
        };
        let public = lookup(&mut client, OPEN_FILM);
        assert!(public["stream"].is_string(), "{public}");
        let hidden = lookup(&mut client, HIDDEN_FILM);
        assert_eq!(
            hidden["error"], "This title is hidden by your Jellyfin folder settings.",
            "{hidden}"
        );
        assert!(hidden["stream"].is_null());
    }
}

#[test]
fn failed_folder_read_still_allows_proven_short_shelves_and_search() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    fake.lists(List::Fails);
    assert_eq!(settled(&mut client)["folders"], "later");
    let all = shelf(&mut client, "movies");
    assert!(all["missing"].is_string(), "{all}");
    assert!(matches!(client.remote_movies(None, 0),
        Err(remote::RemoteFailure::Unavailable(why)) if Some(why) == all["missing"].as_str()));
    for action in ["resume", "recent"] {
        let rows = shelf(&mut client, action);
        assert!(ids(&rows["items"]).contains(&OPEN_FILM), "{rows}");
        assert!(!ids(&rows["items"]).contains(&HIDDEN_FILM));
    }
    let search = request(
        &mut client,
        json!({"action":"search","query":"Film","browse":true}),
    );
    assert!(ids(&search["items"]).contains(&OPEN_FILM), "{search}");
    assert!(!ids(&search["items"]).contains(&HIDDEN_FILM));
    assert!(has_cover(&mut client, OPEN_FILM) && plays(&mut client, OPEN_FILM));
    assert!(!has_cover(&mut client, HIDDEN_FILM) && !plays(&mut client, HIDDEN_FILM));
    let rows = client.remote_continue().unwrap().rows;
    assert!(rows.iter().any(|row| row["id"] == hex(OPEN_FILM)));
    assert!(!rows.iter().any(|row| row["id"] == hex(HIDDEN_FILM)));
    fake.lists(List::Answers);
    let checked = client.remote_movies(None, 0).unwrap();
    assert_eq!(ids(&Value::Array(checked.rows)), THE_REST);
    assert_eq!(fake.asked(FOLDERS), 2);
}

#[test]
fn a_late_folder_failure_proves_cached_home_without_another_shelf_request() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    fake.lists(List::Waits);
    folders(&mut client);
    assert!(on_home(&shelves(&mut client)).is_empty());
    let recent = fake.asked("sortBy=DateCreated");
    fake.lists(List::Fails);
    let reply = settled(&mut client);
    assert_eq!(reply["folders"], "later");
    assert_eq!(on_home(&reply["home"]), THE_REST);
    assert_eq!(fake.asked("sortBy=DateCreated"), recent);
    assert!(plays(&mut client, OPEN_FILM));
    assert!(!plays(&mut client, HIDDEN_FILM));
}

#[test]
fn lookup_in_x_uses_the_same_rule_as_home() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    settled(&mut client);
    let play = request(
        &mut client,
        json!({"action":"play","id":hex(LETTER_FILM),"lookup":true}),
    );
    assert!(play["stream"].is_string(), "{play}");
}

#[test]
fn phone_waiting_for_folders_gets_retryable_lists() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    fake.lists(List::Waits);
    folders(&mut client);
    for page in [
        client.remote_movies(None, 0),
        client.remote_continue(),
        client.remote_search("Film"),
    ] {
        assert!(
            matches!(page,Err(remote::RemoteFailure::Unavailable(why)) if why.contains("loading"))
        );
    }
}

#[test]
fn phone_can_use_the_video_it_browsed_before_folder_discovery() {
    for list in [List::Waits, List::Fails] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        let mut client = fake.client(&dir);
        fake.lists(list);
        if list == List::Waits {
            folders(&mut client);
        } else {
            settled(&mut client);
        }
        let root = Uuid::from_u128(LIBRARY);
        client.remote_children(root, root, 0).unwrap();
        let page = client
            .remote_children(root, Uuid::from_u128(TRIPS), 0)
            .unwrap();
        assert!(page.rows.iter().any(|row| row["id"] == hex(OPEN_FILM)));
        let film = Uuid::from_u128(OPEN_FILM);
        assert!(client.remote_artwork(film).is_ok());
        assert!(client.remote_adopt(film).is_ok());
        assert!(plays(&mut client, OPEN_FILM));
        // One check for the library's storage directory and one for the film's folder.
        assert_eq!(fake.asked(&format!("{}/Ancestors", hex(TRIPS))), 1);
        assert_eq!(fake.asked(&format!("{}/Ancestors", hex(OPEN_FILM))), 1);
        assert_eq!(fake.asked("/Ancestors"), 2);
    }
}

#[test]
fn failed_list_checks_history_next_episode_and_similar_independently() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Fails);
    fake.mark(HIDDEN_SEASON, false);
    let mut client = fake.client(&dir);
    settled(&mut client);
    let history = request(&mut client, json!({"action":"history"}));
    let offered = ids(&history["items"]);
    assert!(
        offered.contains(&WATCHED) && offered.contains(&HIDDEN_NEXT),
        "{history}"
    );
    assert!(!offered.contains(&HIDDEN_FILM));
    let fresh = 0x110;
    fake.world.films.lock().unwrap().push(film(fresh, 0x40));
    let similar = request(&mut client, json!({"action":"similar","id":hex(OPEN_FILM)}));
    assert!(ids(&similar["items"]).contains(&fresh), "{similar}");
    assert!(!ids(&similar["items"]).contains(&HIDDEN_FILM));
}

#[test]
fn local_only_history_is_checked_when_folder_discovery_fails() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut row = film(OPEN_FILM, TRIPS);
    row["LocalOnly"] = true.into();
    row["UserData"] = json!({});
    *fake.world.films.lock().unwrap() = vec![row];
    let mut client = fake.client(&dir);
    shelf(&mut client, "recent");
    let play = request(&mut client, json!({"action":"play","id":hex(OPEN_FILM)}));
    for (position, stopped) in [(60.0, false), (91.0, true)] {
        let reply = request(
            &mut client,
            json!({"action":"observe","stream":play["stream"],
            "position":position,"duration":7200.0,"playing":!stopped,"stopped":stopped,"finished":false}),
        );
        assert!(reply["error"].is_null(), "{reply}");
    }
    policy(&mut client, &dir, false, false);
    fake.lists(List::Fails);
    settled(&mut client);
    let history = request(&mut client, json!({"action":"history"}));
    assert!(ids(&history["items"]).contains(&OPEN_FILM), "{history}");
    assert!(on_home(&history["home"]).contains(&OPEN_FILM));
    assert!(fake.asked("/Ancestors") > 0);
}

#[test]
fn throttled_collections_stop_after_the_first_wave_of_requests() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    let sets = 0x500..0x520;
    *fake.world.folders.lock().unwrap() = sets
        .clone()
        .map(|id| {
            json!({"Id":hex(id),"ParentId":hex(FILMS_DISK),"Name":"Unchecked",
            "Type":"BoxSet","Throttled":true})
        })
        .collect();
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0}),
    );
    let requests: usize = sets
        .map(|id| fake.asked(&format!("parentId={}", hex(id))))
        .sum();
    assert!(
        (1..=4).contains(&requests),
        "{requests} member lists requested"
    );
    assert_eq!(page["entries"], json!([]));
    assert!(page["missing"].is_string());
}

#[test]
fn forty_sets_continue_past_a_broken_collection_without_retry_support() {
    for status in [500, 403, 0] {
        forty_sets(status, false);
    }
}

#[test]
fn retry_checks_only_missing_sets_after_loading_the_next_page() {
    forty_sets(500, true);
}

fn forty_sets(status: u16, retry: bool) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    fake.unmark_all();
    settled(&mut client);
    let sets = 0x500..0x528;
    let broken = 0x501;
    let node = |id, parent| {
        json!({"Id":hex(id),"ParentId":hex(parent),"Name":format!("Set {id}"),
        "Type":"BoxSet","ImageTags":{"Primary":"cover"}})
    };
    *fake.world.folders.lock().unwrap() = sets.clone().map(|id| node(id, FILMS_DISK)).collect();
    *fake.world.films.lock().unwrap() = sets.clone().map(|id| film(id + 0x100, id)).collect();
    if status == 0 {
        let mut films = fake.world.films.lock().unwrap();
        films[1] = node(0x900, broken);
        films.push(node(broken, 0x900));
    } else {
        fake.world.folders.lock().unwrap()[1]["MemberFailure"] = status.into();
    }
    let page = |offset| json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":offset});
    let first = request(&mut client, page(0));
    assert_eq!(first["nextOffset"], 36, "{first}");
    let second = request(&mut client, page(36));
    assert_eq!(ids(&second["entries"]), (0x524..0x528).collect::<Vec<_>>());
    assert!(second["nextOffset"].is_null());
    assert_eq!(ids(&first["entries"]).len(), 35);
    assert!(!ids(&first["entries"]).contains(&broken));
    assert_eq!(first["missingCount"], 1);
    if !retry {
        return;
    }
    let mut again = page(0);
    again["retry"] = true.into();
    let still = request(&mut client, again.clone());
    assert_eq!(still["entries"], json!([]));
    assert_eq!(still["missingCount"], 1);
    fake.world.folders.lock().unwrap()[1]["MemberFailure"] = Value::Null;
    let recovered = request(&mut client, again);
    assert_eq!(ids(&recovered["entries"]), [broken]);
    assert_eq!(recovered["entries"][0]["folderIndex"], 1);
    assert!(recovered["missing"].is_null());
    assert!(client.catalogue.allows_artwork(&hex(broken)));
    assert!(client.catalogue.allows_artwork(&hex(0x527)));
    for id in sets {
        assert_eq!(
            fake.asked(&format!("parentId={}", hex(id))),
            if id == broken { 3 } else { 1 }
        );
    }
    assert_eq!(fake.asked(&format!("parentId={}", hex(LIBRARY))), 2);
}

fn flattened_library(parent: u128, list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(list);
    let mut hidden = film(HIDDEN_FILM, parent);
    hidden["AtRoot"] = true.into();
    let mut open = film(OPEN_FILM, TRIPS);
    open["AtRoot"] = true.into();
    *fake.world.films.lock().unwrap() = vec![hidden, open];
    let mut client = fake.client(&dir);
    if list == List::Waits {
        assert_eq!(folders(&mut client)["folders"], "loading");
    } else {
        settled(&mut client);
    }
    let root = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    let page = request(&mut client, root.clone());
    assert!(!page.to_string().contains(&hex(HIDDEN_FILM)), "{page}");
    let hidden = Uuid::from_u128(HIDDEN_FILM);
    assert!(client.remote_artwork(hidden).is_err());
    assert!(client.remote_adopt(hidden).is_err());
    assert_eq!(fake.asked(&format!("{}/Images/", hex(HIDDEN_FILM))), 0);
    fake.lists(List::Answers);
    settled(&mut client);
    let again = request(&mut client, root);
    assert!(ids(&again["entries"]).contains(&OPEN_FILM), "{again}");
    assert!(!again.to_string().contains(&hex(HIDDEN_FILM)));
}

#[test]
fn flattened_library_checks_a_movies_parent() {
    flattened_library(BEACH, List::Answers);
}
#[test]
fn flattened_library_checks_a_movies_grandparents() {
    flattened_library(DEEP, List::Answers);
}
#[test]
fn flattened_library_waits_for_folder_evidence() {
    flattened_library(DEEP, List::Waits);
}
#[test]
fn flattened_library_proves_ancestry_on_503() {
    flattened_library(DEEP, List::Unavailable);
}

#[test]
fn flattened_library_checks_each_page_without_losing_the_server_cursor() {
    for (list, late) in [
        (List::Waits, false),
        (List::Unavailable, false),
        (List::Waits, true),
    ] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        fake.lists(list);
        let mut films = Vec::new();
        let mut expected = Vec::new();
        for i in 0..100 {
            let parent = 0x900 + i;
            let hidden = i % 11 == 0;
            let mut row = film(0x700 + i, parent);
            row["AtRoot"] = true.into();
            films.push(row);
            let above = if hidden { BEACH } else { TRIPS };
            fake.world
                .folders
                .lock()
                .unwrap()
                .push(folder(parent, above, "A directory"));
            if !hidden {
                expected.push(0x700 + i);
            }
        }
        *fake.world.films.lock().unwrap() = films;
        let mut client = fake.client(&dir);
        if list == List::Waits {
            assert_eq!(folders(&mut client)["folders"], "loading");
        } else {
            assert_eq!(settled(&mut client)["folders"], "later");
        }
        thread::scope(|scope| {
            if late {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(200));
                    fake.lists(List::Answers);
                });
            }
            let mut seen = Vec::new();
            for offset in [0, 36, 72] {
                let page = request(
                    &mut client,
                    json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":offset}),
                );
                assert!(page["error"].is_null(), "{page}");
                seen.extend(ids(&page["entries"]).into_iter().filter(|id| *id >= 0x700));
                assert_eq!(
                    page["nextOffset"].as_u64(),
                    (offset < 72).then_some(offset + 36)
                );
            }
            assert_eq!(seen, expected);
            if late {
                assert_eq!(fake.asked("/Ancestors"), 0);
            }
        });
    }
}

#[test]
fn flattened_library_checks_sets_by_members_after_503() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let set = 0x500;
    // BoxSet belongs in the library listing, outside the physical folder scan.
    fake.world
        .films
        .lock()
        .unwrap()
        .push(json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}));
    fake.world.films.lock().unwrap().push(film(0x501, set));
    let mut client = fake.client(&dir);
    settled(&mut client);
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0}),
    );
    assert!(ids(&page["entries"]).contains(&set), "{page}");
    assert!(has_cover(&mut client, set));
    fake.lists(List::Answers);
    time_passes(&client);
    assert_eq!(settled(&mut client)["hiddenSet"], 1);
    assert!(!has_cover(&mut client, set), "old proof expired");
    let again = request(
        &mut client,
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0}),
    );
    assert!(has_cover(&mut client, set), "{again}");
}

#[test]
fn unavailable_folder_list_checks_the_collection_ancestry_before_its_members() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let (hidden, ordinary) = (0x500, 0x501);
    let storage = 0x504;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(folder(storage, COLLECTIONS, "Sets"));
    let mut movie = film(0x502, TRIPS);
    movie["InSet"] = hex(hidden).into();
    let mut other_movie = film(0x503, TRIPS);
    other_movie["InSet"] = hex(ordinary).into();
    *fake.world.films.lock().unwrap() = vec![
        json!({"Id":hex(hidden),"ParentId":hex(DEEP),"Type":"BoxSet","Name":"Hidden set",
            "AtRoot":true,"ImageTags":{"Primary":"private-cover"}}),
        json!({"Id":hex(ordinary),"ParentId":hex(storage),"Type":"BoxSet","Name":"Ordinary set","AtRoot":true}),
        movie,
        other_movie,
    ];
    let mut client = fake.client(&dir);
    assert_eq!(settled(&mut client)["folders"], "later");
    let page = request(&mut client, first_page());
    assert!(!ids(&page["entries"]).contains(&hidden), "{page}");
    assert!(ids(&page["entries"]).contains(&ordinary), "{page}");
    assert!(has_cover(&mut client, ordinary), "{page}");
    assert!(!has_cover(&mut client, hidden));
    assert_eq!(fake.asked(&format!("{}/Images/", hex(hidden))), 0);

    let ancestors = format!("{}/Ancestors", hex(ordinary));
    assert_eq!(fake.asked(&ancestors), 1);
    fake.world.films.lock().unwrap()[1]["AncestorFailure"] = 500.into();

    fake.lists(List::Answers);
    time_passes(&client);
    assert_eq!(settled(&mut client)["hiddenSet"], 1);
    let page = request(&mut client, first_page());
    assert!(!ids(&page["entries"]).contains(&hidden), "{page}");
    assert!(ids(&page["entries"]).contains(&ordinary), "{page}");
    assert!(has_cover(&mut client, ordinary));
    assert!(!has_cover(&mut client, hidden));
    assert_eq!(fake.asked(&ancestors), 1);
}

#[test]
fn unselected_collections_library_does_not_hide_sets_in_movies_without_a_folder_list() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let (ordinary, tagged, named) = (0x500, 0x501, 0x502);
    let mut films = Vec::new();
    for (set, name, tagged_folder) in [
        (ordinary, "Sets", false),
        (tagged, "Restricted sets", true),
        (named, "Adult", false),
    ] {
        let storage = set + 0x10;
        let row = folder(storage, COLLECTIONS, name);
        fake.world
            .folders
            .lock()
            .unwrap()
            .push(if tagged_folder { marked(row) } else { row });
        films.push(
            json!({"Id":hex(set),"ParentId":hex(storage),"Type":"BoxSet",
            "Name":format!("Set {set}"),"AtRoot":true}),
        );
        let mut movie = film(set + 0x20, TRIPS);
        movie["InSet"] = hex(set).into();
        films.push(movie);
    }
    *fake.world.films.lock().unwrap() = films;
    let mut client = fake.client(&dir);
    let configure = |client: &mut Jellyfin, private: Value| {
        let policy = request(
            client,
            json!({"action":"visibility","libraries":true,"show_adult":false,
                "private_libraries":private,"allowed_libraries":[hex(LIBRARY)],"check_folders":true}),
        );
        assert!(policy["error"].is_null(), "{policy}");
        assert_eq!(settled(client)["folders"], "later");
        policy
    };
    let policy = configure(&mut client, json!([]));
    assert!(
        policy["choices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["id"] == hex(COLLECTIONS) && row["shown"] == false }),
        "{policy}"
    );

    let page = request(&mut client, first_page());
    let visible = ids(&page["entries"]);
    assert!(!visible.contains(&tagged), "{page}");
    assert!(!visible.contains(&named), "{page}");
    assert!(visible.contains(&ordinary), "{page}");
    assert_eq!(fake.asked(&format!("{}/Ancestors", hex(ordinary))), 1);

    configure(&mut client, json!([hex(COLLECTIONS)]));
    let page = request(&mut client, first_page());
    assert!(!ids(&page["entries"]).contains(&ordinary), "{page}");
}

#[test]
fn server_label_hides_unselected_collections_without_a_folder_list() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let (storage, set) = (0x500, 0x501);
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(folder(storage, COLLECTIONS, "Sets"));
    let mut movie = film(OPEN_FILM, TRIPS);
    movie["InSet"] = hex(set).into();
    *fake.world.films.lock().unwrap() = vec![
        json!({"Id":hex(set),"ParentId":hex(storage),"Type":"BoxSet","Name":"Set","AtRoot":true}),
        movie,
    ];
    let mut client = fake.client(&dir);
    for server_adult in [false, true] {
        fake.world
            .collections_adult
            .store(server_adult, Ordering::SeqCst);
        let policy = request(
            &mut client,
            json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[],
                "allowed_libraries":[hex(LIBRARY)],"check_folders":true}),
        );
        assert!(policy["error"].is_null(), "{policy}");
        assert_eq!(settled(&mut client)["folders"], "later");
        let page = request(&mut client, first_page());
        assert_eq!(
            ids(&page["entries"]).contains(&set),
            !server_adult,
            "{page}"
        );
        assert_eq!(has_cover(&mut client, set), !server_adult);
    }
}

#[test]
fn flattened_library_never_probes_another_allowed_root_as_a_child() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(folder(SHOWS, FILMS_DISK, "Shows"));
    let mut client = fake.client(&dir);
    let answer = request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[],
        "allowed_libraries":[hex(LIBRARY),hex(SHOWS)],"check_folders":true}),
    );
    assert!(answer["error"].is_null(), "{answer}");
    settled(&mut client);
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0}),
    );
    assert!(!ids(&page["entries"]).contains(&SHOWS));
    assert_eq!(fake.asked(&format!("{}/Ancestors", hex(SHOWS))), 0);
    let shows = request(
        &mut client,
        json!({"action":"children","root":hex(SHOWS),"parent":hex(SHOWS),"offset":0}),
    );
    assert!(shows["entries"].is_array(), "{shows}");
}

#[test]
fn music_library_hides_albums_under_artists_in_hidden_folders() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let (music, hidden_artist, open_artist, hidden_album, open_album) =
        (0xa3, 0x501, 0x502, 0x601, 0x602);
    fake.world.folders.lock().unwrap().extend([
        json!({"Id":hex(hidden_artist),"ParentId":hex(BEACH),"Type":"MusicArtist","Name":"Hidden Artist"}),
        json!({"Id":hex(open_artist),"ParentId":hex(TRIPS),"Type":"MusicArtist","Name":"Open Artist"}),
        json!({"Id":hex(hidden_album),"ParentId":hex(hidden_artist),"Type":"MusicAlbum","Name":"Hidden Album"}),
        json!({"Id":hex(open_album),"ParentId":hex(open_artist),"Type":"MusicAlbum","Name":"Open Album"}),
    ]);
    let mut client = fake.client(&dir);
    let ready = settled(&mut client);
    assert_eq!(ready["hiddenSet"], 1, "{ready}");
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(music),"parent":hex(music),"offset":0,"music":true}),
    );
    assert_eq!(ids(&page["entries"]), [open_album], "{page}");
}

#[test]
fn flattened_library_can_open_a_music_album_after_503() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let music = 0xa3;
    let album = 0x600;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(json!({"Id":hex(album),"ParentId":hex(music),"Type":"MusicAlbum","Name":"First"}));
    let mut client = fake.client(&dir);
    settled(&mut client);
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(music),"parent":hex(music),"offset":0,"music":true}),
    );
    assert_eq!(ids(&page["entries"]), [album], "{page}");
}

#[test]
fn flattened_library_keeps_proven_neighbours_of_refused_titles() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    fake.world.folders.lock().unwrap().clear();
    let rows = (0..36)
        .map(|n| {
            let mut row = film(0x700 + n, 0x900 + n);
            row["AtRoot"] = true.into();
            if n < 2 {
                row["AncestorFailure"] = if n == 0 { 500 } else { 404 }.into();
            }
            row
        })
        .collect();
    *fake.world.films.lock().unwrap() = rows;
    let mut client = fake.client(&dir);
    assert_eq!(settled(&mut client)["folders"], "later");
    let list = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    let page = request(&mut client, list.clone());
    assert_eq!(
        ids(&page["entries"]),
        (0x702..0x724).collect::<Vec<_>>(),
        "{page}"
    );
    assert!(page["missing"].is_string());
    for n in [0x700, 0x701] {
        assert!(!has_cover(&mut client, n));
    }
    for film in fake.world.films.lock().unwrap().iter_mut() {
        film["AncestorFailure"] = Value::Null;
    }
    let again = request(&mut client, list);
    assert_eq!(ids(&again["entries"]).len(), 36);
    assert!(again["missing"].is_null());
}

#[test]
fn reload_restarts_the_partial_film_list_at_the_first_page() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    fake.world.folders.lock().unwrap().clear();
    *fake.world.films.lock().unwrap() = (0..75)
        .map(|n| {
            let mut row = film(0x700 + n, 0x900 + n);
            row["AtRoot"] = true.into();
            if n == 2 {
                row["AncestorFailure"] = 500.into();
            }
            row
        })
        .collect();
    let mut client = fake.client(&dir);
    settled(&mut client);
    let mut list =
        json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    let first = request(&mut client, list.clone());
    assert!(first["missing"].is_string(), "{first}");
    list["offset"] = 36.into();
    let second = request(&mut client, list.clone());
    assert_eq!(second["nextOffset"], 72);
    list["offset"] = 0.into();
    assert_eq!(first["reloadFolder"], true);
    fake.world.films.lock().unwrap()[2]["AncestorFailure"] = Value::Null;
    let retry = request(&mut client, list);
    assert_eq!(ids(&retry["entries"]), (0x700..0x724).collect::<Vec<_>>());
    assert_eq!(retry["nextOffset"], 36);
    assert!(retry["missing"].is_null());
    assert!(has_cover(&mut client, 0x702));
}

#[test]
fn unavailable_folders_do_not_interrupt_music() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    // Siblings share an ancestry proof. Give each album its own storage folder.
    *fake.world.folders.lock().unwrap() = (0..2)
        .map(|i| {
            json!({"Id":hex(0x600+i),"ParentId":hex(0x800+i),"Type":"MusicAlbum",
            "Name":"Album","AncestorFailure":if i==1 {Some(500)} else {None}})
        })
        .collect();
    let mut client = fake.client(&dir);
    settled(&mut client);
    let list =
        json!({"action":"children","root":hex(0xa3),"parent":hex(0xa3),"offset":0,"music":true});
    let page = request(&mut client, list);
    assert_eq!(ids(&page["entries"]), [0x600, 0x601], "{page}");
    assert!(page["missing"].is_null());
    assert_eq!(fake.asked("/Ancestors"), 0);
}

#[test]
fn restricted_virtual_view_cannot_prove_its_own_films() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    fake.world.folders.lock().unwrap().push(film(0x700, 0xa4));
    let mut client = fake.client(&dir);
    let answer = request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[],"allowed_libraries":[hex(0xa4)],"check_folders":true}),
    );
    assert!(answer["error"].is_null(), "{answer}");
    settled(&mut client);
    let page = request(
        &mut client,
        json!({"action":"children","root":hex(0xa4),"parent":hex(0xa4),"offset":0}),
    );
    assert_eq!(page["entries"], json!([]), "{page}");
    assert!(page["error"].is_null());
    assert!(!has_cover(&mut client, 0x700));
}

#[test]
fn collection_uses_a_visible_movie_without_granting_the_movie() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let set = 0x500;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}));
    let mut films = vec![film(0x501, DEEP), film(0x502, TRIPS)];
    for row in &mut films {
        row["InSet"] = hex(set).into();
    }
    *fake.world.films.lock().unwrap() = films;
    let mut client = fake.client(&dir);
    settled(&mut client);
    let list = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    let page = request(&mut client, list.clone());
    assert!(ids(&page["entries"]).contains(&set), "{page}");
    assert!(has_cover(&mut client, set), "{page}");
    assert_eq!(fake.asked(&format!("{}/Images/", hex(0x501))), 0);
    assert_eq!(fake.asked(&format!("{}/Images/", hex(0x502))), 1);
    assert!(!has_cover(&mut client, 0x502));
    fake.world.folders.lock().unwrap().last_mut().unwrap()["ImageTags"] =
        json!({"Primary":"custom"});
    request(&mut client, list);
    assert!(has_cover(&mut client, set));
    assert_eq!(fake.asked(&format!("{}/Images/", hex(set))), 1);
}

#[test]
fn collection_cover_skips_visible_series_without_artwork_and_hidden_movie() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let set = 0x500;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}));
    let mut series = folder(SHOW, SHOWS_DISK, "Show");
    series["Type"] = "Series".into();
    let mut members = vec![series, film(HIDDEN_FILM, DEEP), film(OPEN_FILM, TRIPS)];
    for row in &mut members {
        row["InSet"] = hex(set).into();
    }
    *fake.world.films.lock().unwrap() = members;
    let mut client = fake.client(&dir);
    settled(&mut client);
    let page = request(&mut client, first_page());
    assert!(ids(&page["entries"]).contains(&set), "{page}");
    assert!(
        has_cover(&mut client, set),
        "missing borrowed cover: {page}"
    );
    assert_eq!(fake.asked(&format!("{}/Images/", hex(HIDDEN_FILM))), 0);
    assert_eq!(fake.asked(&format!("{}/Images/Primary", hex(OPEN_FILM))), 1);
    assert!(!has_cover(&mut client, OPEN_FILM));
    assert!(!plays(&mut client, OPEN_FILM));
}

#[test]
fn collection_cover_uses_series_artwork_with_adult_content_enabled() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let set = 0x500;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}));
    let mut series = folder(HIDDEN_SHOW, BEACH, "Show");
    series["Type"] = "Series".into();
    series["InSet"] = hex(set).into();
    series["ImageTags"] = json!({"Thumb":"thumb"});
    *fake.world.films.lock().unwrap() = vec![series];
    let mut client = fake.client(&dir);
    policy(&mut client, &dir, true, false);
    let page = request(&mut client, first_page());
    assert!(ids(&page["entries"]).contains(&set), "{page}");
    assert!(
        has_cover(&mut client, set),
        "missing borrowed cover: {page}"
    );
    assert_eq!(fake.asked(&format!("{}/Images/Thumb", hex(HIDDEN_SHOW))), 1);
    assert!(!has_cover(&mut client, HIDDEN_SHOW));

    fake.world.folders.lock().unwrap().last_mut().unwrap()["ImageTags"] =
        json!({"Primary":"custom"});
    request(&mut client, first_page());
    assert!(has_cover(&mut client, set));
    assert_eq!(fake.asked(&format!("{}/Images/Primary", hex(set))), 1);
}

fn unavailable_library(fake: &Fake, count: u128, same_parent: bool) {
    fake.lists(List::Unavailable);
    fake.world.folders.lock().unwrap().clear();
    *fake.world.films.lock().unwrap() = (0..count)
        .map(|n| {
            let mut row = film(0x700 + n, if same_parent { FILMS_DISK } else { 0x900 + n });
            row["AtRoot"] = true.into();
            row
        })
        .collect();
}

fn first_page() -> Value {
    json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0})
}

#[test]
fn unavailable_library_tries_another_sibling_after_a_refusal() {
    for code in [500, 404] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        unavailable_library(&fake, 36, true);
        fake.world.films.lock().unwrap()[0]["AncestorFailure"] = code.into();
        let mut client = fake.client(&dir);
        settled(&mut client);
        let page = request(&mut client, first_page());
        assert_eq!(ids(&page["entries"]), (0x701..0x724).collect::<Vec<_>>());
        assert!(page["missing"].is_string());
        assert!(!has_cover(&mut client, 0x700));
        assert_eq!(fake.asked("/Ancestors"), 2);
        fake.world.films.lock().unwrap()[0]["AncestorFailure"] = Value::Null;
        assert_eq!(
            ids(&request(&mut client, first_page())["entries"]).len(),
            36
        );
    }
}

#[test]
fn unavailable_library_restricted_missing_ancestry_can_recover() {
    for code in [404, 200] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        unavailable_library(&fake, 2, true);
        fake.world.films.lock().unwrap()[0]["AncestorFailure"] = code.into();
        let mut client = fake.client(&dir);
        let answer = request(
            &mut client,
            json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[],"allowed_libraries":[hex(LIBRARY)],"check_folders":true}),
        );
        assert!(answer["error"].is_null(), "{answer}");
        settled(&mut client);
        let page = request(&mut client, first_page());
        assert!(page["missing"].is_string(), "{page}");
        assert_eq!(ids(&page["entries"]), [0x701]);
        fake.world.films.lock().unwrap()[0]["AncestorFailure"] = Value::Null;
        fake.lists(List::Answers);
        time_passes(&client);
        assert_eq!(settled(&mut client)["hiddenSet"], 1);
        assert_eq!(
            ids(&request(&mut client, first_page())["entries"]),
            [0x700, 0x701]
        );
    }
}

#[test]
fn unavailable_library_has_one_deadline_for_all_ancestor_requests() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    unavailable_library(&fake, 36, false);
    for row in fake.world.films.lock().unwrap().iter_mut() {
        row["DelayMs"] = 900.into();
    }
    let mut client = fake.client(&dir);
    settled(&mut client);
    let Session::Ready(server) = &client.session else {
        panic!("nobody is signed in");
    };
    let server = Arc::clone(server);
    server.ancestry_requests.lock().unwrap().clear();
    let start = Instant::now();
    let page = request(&mut client, first_page());
    assert!(
        start.elapsed() < Duration::from_secs(7),
        "{:?}",
        start.elapsed()
    );
    assert!(
        page["error"]
            .as_str()
            .is_some_and(|message| message.contains("folders")),
        "{page}"
    );
    // The workers visit folders in hash order. Any particular request may
    // still be in flight at the deadline. Only finished checks can be reused.
    // probe_parallel joins every worker. Count calls at the client: a socket
    // accepted before the deadline can still reach the test server log later.
    let sent = std::mem::take(&mut *server.ancestry_requests.lock().unwrap());
    let unique: std::collections::HashSet<_> = sent.iter().copied().collect();
    assert_eq!(unique.len(), sent.len(), "duplicate in the first page");
    let visibility = server.visibility().unwrap();
    let mut pending = Vec::new();
    for row in fake.world.films.lock().unwrap().iter_mut() {
        row["DelayMs"] = Value::Null;
        let id = Uuid::parse_str(row["Id"].as_str().unwrap()).unwrap();
        if visibility.cached_ancestry(id, row, 0) == Some(true) {
            assert!(unique.contains(&id), "missing proof: {id}");
        } else {
            pending.push(id);
        }
    }
    assert!(!pending.is_empty() && pending.len() < 36);
    assert_eq!(
        ids(&request(&mut client, first_page())["entries"]).len(),
        36
    );
    let mut retried = std::mem::take(&mut *server.ancestry_requests.lock().unwrap());
    pending.sort();
    retried.sort();
    assert_eq!(retried, pending, "retry exactly the unfinished checks");
}

#[test]
fn unavailable_library_checks_playlist_members_instead_of_the_virtual_container() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.lists(List::Unavailable);
    let mut films = vec![
        json!({"Id":hex(0x500),"Name":"Playlist","Type":"Playlist","ParentId":hex(FILMS_DISK),"AncestorFailure":500}),
        film(0x501, DEEP),
        film(0x502, TRIPS),
    ];
    for row in &mut films[1..] {
        row["InSet"] = hex(0x500).into();
    }
    *fake.world.films.lock().unwrap() = films;
    let mut client = fake.client(&dir);
    settled(&mut client);
    assert!(ids(&request(&mut client, first_page())["entries"]).contains(&0x500));
    assert_eq!(fake.asked(&format!("{}/Ancestors", hex(0x500))), 0);
    let mut list = first_page();
    list["parent"] = hex(0x500).into();
    let page = request(&mut client, list);
    assert_eq!(ids(&page["entries"]), [0x502], "{page}");
}

#[test]
fn restricted_phone_can_fetch_the_cover_and_still_open_a_checked_collection() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let set = 0x500;
    let mut movie = film(0x501, TRIPS);
    movie["InSet"] = hex(set).into();
    *fake.world.films.lock().unwrap() = vec![
        json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set","AncestorFailure":404}),
        movie,
    ];
    let mut client = fake.client(&dir);
    let policy = request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"allowed_libraries":[hex(LIBRARY)],"check_folders":true}),
    );
    assert!(policy["error"].is_null(), "{policy}");
    assert_eq!(settled(&mut client)["hiddenSet"], 1);
    let root = Uuid::from_u128(LIBRARY);
    let page = client.remote_children(root, root, 0).unwrap();
    assert!(page.rows.iter().any(|row| row["id"] == hex(set)));
    assert!(client.remote_artwork(Uuid::from_u128(set)).is_ok());
    let contents = client
        .remote_children(root, Uuid::from_u128(set), 0)
        .unwrap();
    assert!(contents.rows.iter().any(|row| row["id"] == hex(0x501)));
    assert_eq!(fake.asked(&format!("{}/Ancestors", hex(set))), 0);
}

#[test]
fn review_retry_checks_untried_siblings_first() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    unavailable_library(&fake, 1, true);
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = 500.into();
    let mut client = fake.client(&dir);
    settled(&mut client);
    let _ = request(&mut client, first_page());
    assert_eq!(fake.asked("/Ancestors"), 1);
    fake.world.log.lock().unwrap().clear();
    fake.world
        .films
        .lock()
        .unwrap()
        .push(film(0x701, FILMS_DISK));
    let page = request(&mut client, first_page());
    assert_eq!(ids(&page["entries"]), [0x701], "{page}");
    let log = fake.world.log.lock().unwrap();
    let first = log.iter().find(|p| p.contains("/Ancestors")).unwrap();
    assert!(first.contains(&hex(0x701)), "{log:?}");
}

#[test]
fn review_playlist_inside_a_set_does_not_acquire_a_denial() {
    for restricted in [false, true] {
        let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
        fake.lists(List::Unavailable);
        let set = 0x500;
        *fake.world.films.lock().unwrap() = vec![
            json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}),
            json!({"Id":hex(0x501),"ParentId":hex(FILMS_DISK),"Type":"Playlist","Name":"Mix",
            "InSet":hex(set),"AncestorFailure":404}),
        ];
        let mut client = fake.client(&dir);
        if restricted {
            let policy = request(
                &mut client,
                json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"allowed_libraries":[hex(LIBRARY)],"check_folders":true}),
            );
            assert!(policy["error"].is_null(), "{policy}");
        }
        settled(&mut client);
        let page = request(&mut client, first_page());
        assert_eq!(fake.asked(&format!("{}/Ancestors", hex(0x501))), 0);
        assert!(ids(&page["entries"]).contains(&set), "{page}");
        assert!(ids(&page["entries"]).contains(&0x501), "{page}");
    }
}

fn incomplete_folders(fake: &Fake, client: &mut Jellyfin, list: List) {
    fake.lists(list);
    if list == List::Waits {
        assert_eq!(folders(client)["folders"], "loading");
    } else {
        settled(client);
    }
    let Session::Ready(server) = &client.session else {
        panic!("signed out")
    };
    assert!(server.visibility().unwrap().folders().waiting());
}

fn remote_loading(list: List, artwork: bool) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    // Keep a previously listed copy on each device. A copy is not new ancestry proof.
    let rows = fake.world.films.lock().unwrap().clone();
    let Session::Ready(server) = &client.session else {
        panic!("signed out")
    };
    let policy = server.visibility().unwrap();
    let copies = rows
        .iter()
        .map(|row| {
            (
                super::super::discover::project(row, true, &policy).unwrap(),
                super::super::discover::Source::listed(None),
            )
        })
        .collect();
    client
        .remote
        .catalogue
        .keep_copies(Shelf::Offered, copies, 10, &client.viewing)
        .unwrap();
    incomplete_folders(&fake, &mut client, list);
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = 500.into();
    let mut asked = |id| {
        let item = Uuid::from_u128(id);
        if artwork {
            client.plan_picture(item, false).map(drop)
        } else {
            client.remote_adopt(item).map(drop)
        }
    };
    assert!(asked(HIDDEN_FILM).is_err());
    assert_eq!(
        asked(OPEN_FILM),
        Err(remote::RemoteFailure::Unavailable(
            Failure::FoldersLoading.message()
        ))
    );
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = Value::Null;
    assert!(asked(OPEN_FILM).is_ok());
    assert!(asked(HIDDEN_FILM).is_err());
}

fn check_remote_adopt(list: List) {
    remote_loading(list, false);
}

fn check_plan_picture(list: List) {
    remote_loading(list, true);
}

fn title_reports_unchecked_ancestry(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    incomplete_folders(&fake, &mut client, list);
    let Session::Ready(server) = &client.session else {
        panic!("signed out")
    };
    let policy = server.visibility().unwrap();
    let ask = |id| title(server, &policy, Uuid::from_u128(id), &client.viewing);
    assert!(ask(HIDDEN_FILM).is_err());
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = 500.into();
    assert!(matches!(ask(OPEN_FILM), Err(Failure::FoldersLoading)));
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = Value::Null;
    assert!(ask(OPEN_FILM).is_ok());
    assert!(ask(HIDDEN_FILM).is_err());
}

fn similar_releases_verified_movies(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.mark(LETTER, true);
    let mut client = fake.client(&dir);
    shelves(&mut client);
    request(&mut client, json!({"action":"opened","id":hex(OPEN_FILM)}));
    incomplete_folders(&fake, &mut client, list);
    let fresh = 0x110;
    let mut row = film(fresh, 0x40);
    row["AncestorFailure"] = 500.into();
    fake.world.films.lock().unwrap().push(row);
    let action = json!({"action":"similar","id":hex(OPEN_FILM)});
    let pending = request(&mut client, action.clone());
    assert_eq!(pending, json!({"items":[],"foldersLoading":true}));
    fake.world.films.lock().unwrap().last_mut().unwrap()["AncestorFailure"] = Value::Null;
    let ready = request(&mut client, action);
    assert!(ids(&ready["items"]).contains(&fresh), "{ready}");
    assert!(!ids(&ready["items"]).contains(&HIDDEN_FILM), "{ready}");
}

#[test]
fn issue_2025_similar_keeps_proven_movies_when_folder_list_fails() {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let mut client = fake.client(&dir);
    shelves(&mut client);
    request(&mut client, json!({"action":"opened","id":hex(OPEN_FILM)}));
    incomplete_folders(&fake, &mut client, List::Fails);
    let fresh = 0x110;
    let mut unchecked = film(0x111, 0x41);
    unchecked["AncestorFailure"] = 500.into();
    fake.world
        .films
        .lock()
        .unwrap()
        .extend([film(fresh, 0x40), unchecked]);
    let related = request(&mut client, json!({"action":"similar","id":hex(OPEN_FILM)}));
    assert!(related["error"].is_null(), "{related}");
    assert!(ids(&related["items"]).contains(&fresh), "{related}");
    assert!(!ids(&related["items"]).contains(&HIDDEN_FILM), "{related}");
    assert!(!ids(&related["items"]).contains(&0x111), "{related}");
}

fn borrowed_cover_requires_a_proven_member(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    let set = 0x500;
    fake.world
        .folders
        .lock()
        .unwrap()
        .push(json!({"Id":hex(set),"ParentId":hex(FILMS_DISK),"Type":"BoxSet","Name":"Set"}));
    let mut movies = vec![film(HIDDEN_FILM, DEEP), film(OPEN_FILM, TRIPS)];
    for row in &mut movies {
        row["InSet"] = hex(set).into();
    }
    movies[1]["AncestorFailure"] = 500.into();
    *fake.world.films.lock().unwrap() = movies;
    let mut client = fake.client(&dir);
    incomplete_folders(&fake, &mut client, list);
    let page = request(&mut client, first_page());
    assert!(!page.to_string().contains(&hex(HIDDEN_FILM)), "{page}");
    assert!(!has_cover(&mut client, set));
    fake.world.films.lock().unwrap()[1]["AncestorFailure"] = Value::Null;
    let page = request(&mut client, first_page());
    assert!(ids(&page["entries"]).contains(&set), "{page}");
    assert!(has_cover(&mut client, set), "{page}");
    let Session::Ready(server) = &client.session else {
        panic!("signed out")
    };
    let policy = server.visibility().unwrap();
    assert!(!policy.folders().hides(&hex(OPEN_FILM)));
    assert!(policy.folders().hides(&hex(HIDDEN_FILM)));
    assert_eq!(fake.asked(&format!("{}/Images/", hex(HIDDEN_FILM))), 0);
    assert_eq!(fake.asked(&format!("{}/Images/", hex(OPEN_FILM))), 1);
}

fn actor_credits_release_verified_movies(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.mark(LETTER, true);
    fake.world.films.lock().unwrap()[0]["People"] =
        json!([{"Type":"Actor","Name":"Ada","Id":hex(0x40)}]);
    let mut client = fake.client(&dir);
    shelves(&mut client);
    let play = request(&mut client, json!({"action":"play","id":hex(OPEN_FILM)}));
    let stream = play["stream"].as_str().unwrap();
    let _reader = DirectStream::open(stream).unwrap();
    incomplete_folders(&fake, &mut client, list);
    fake.world.films.lock().unwrap().push(film(0x110, 0x40));
    if list == List::Fails {
        let mut unchecked = film(0x111, 0x41);
        unchecked["AncestorFailure"] = 500.into();
        fake.world.films.lock().unwrap().push(unchecked);
    }
    let credits = focus(stream, Some(0)).unwrap();
    assert_eq!(
        credits["otherMovies"],
        json!([{"title":"Film 110","year":null}])
    );
}

fn following_checks_the_next_episode_before_returning(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.world
        .films
        .lock()
        .unwrap()
        .push(episode(WATCHED, SEASON, SHOW, true));
    let mut client = fake.client(&dir);
    shelves(&mut client);
    let play = request(&mut client, json!({"action":"play","id":hex(WATCHED)}));
    for (at, stopped) in [(7190.0, false), (7200.0, true)] {
        request(
            &mut client,
            json!({"action":"observe","stream":play["stream"],"position":at,
                "duration":7200.0,"playing":!stopped,"stopped":stopped,"finished":stopped}),
        );
    }
    incomplete_folders(&fake, &mut client, list);
    let action = json!({"action":"following","id":hex(WATCHED)});
    let hidden = request(&mut client, action.clone());
    assert_eq!(hidden["items"], json!([]), "{hidden}");
    let next = 0x202;
    fake.world.episodes.lock().unwrap()[1] = episode(next, 0x24, SHOW, false);
    fake.world.episodes.lock().unwrap()[1]["AncestorFailure"] = 500.into();
    let pending = request(&mut client, action.clone());
    assert_eq!(pending, json!({"items":[],"foldersLoading":true}));
    fake.world.episodes.lock().unwrap()[1]["AncestorFailure"] = Value::Null;
    let ready = request(&mut client, action);
    assert_eq!(ids(&ready["items"]), [next], "{ready}");
    assert!(client.remote_adopt(Uuid::from_u128(HIDDEN_FILM)).is_err());
}

fn lookup_releases_verified_movies(list: List) {
    let (fake, dir) = (Fake::new(), tempfile::tempdir().unwrap());
    fake.mark(LETTER, true);
    let mut client = fake.client(&dir);
    incomplete_folders(&fake, &mut client, list);
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = 500.into();
    let action = json!({"action":"lookup","query":"Film"});
    let pending = request(&mut client, action.clone());
    assert!(
        !pending.to_string().contains(&hex(HIDDEN_FILM)),
        "{pending}"
    );
    assert_eq!(pending["error"], Failure::FoldersLoading.message());
    let fresh = 0x110;
    // The first film has no answer. A film from another folder can still be shown.
    fake.world.films.lock().unwrap().push(film(fresh, 0x40));
    let partial = request(&mut client, action.clone());
    assert_eq!(ids(&partial["items"]), [fresh], "{partial}");
    assert_eq!(partial["foldersLoading"], true, "{partial}");
    fake.world.films.lock().unwrap()[0]["AncestorFailure"] = Value::Null;
    let ready = request(&mut client, action);
    assert_eq!(ids(&ready["items"]), [OPEN_FILM, fresh], "{ready}");
    assert!(ready["foldersLoading"].is_null(), "{ready}");
}

macro_rules! incomplete_folder_cases {
    ($check:ident, $waiting:ident, $failed:ident) => {
        #[test]
        fn $waiting() {
            $check(List::Waits);
        }

        #[test]
        fn $failed() {
            $check(List::Fails);
        }
    };
}

incomplete_folder_cases!(
    check_remote_adopt,
    issue_2025_check_remote_adopt_waiting,
    issue_2025_check_remote_adopt_failed
);

incomplete_folder_cases!(
    check_plan_picture,
    issue_2025_check_plan_picture_waiting,
    issue_2025_check_plan_picture_failed
);

incomplete_folder_cases!(
    title_reports_unchecked_ancestry,
    issue_2025_title_reports_unchecked_ancestry_waiting,
    issue_2025_title_reports_unchecked_ancestry_failed
);

incomplete_folder_cases!(
    similar_releases_verified_movies,
    issue_2025_similar_releases_verified_movies_waiting,
    issue_2025_similar_releases_verified_movies_failed
);

incomplete_folder_cases!(
    borrowed_cover_requires_a_proven_member,
    issue_2025_borrowed_cover_requires_a_proven_member_waiting,
    issue_2025_borrowed_cover_requires_a_proven_member_failed
);

incomplete_folder_cases!(
    actor_credits_release_verified_movies,
    issue_2025_actor_credits_release_verified_movies_waiting,
    issue_2025_actor_credits_release_verified_movies_failed
);

incomplete_folder_cases!(
    following_checks_the_next_episode_before_returning,
    issue_2025_following_checks_the_next_episode_before_returning_waiting,
    issue_2025_following_checks_the_next_episode_before_returning_failed
);

incomplete_folder_cases!(
    lookup_releases_verified_movies,
    issue_2025_lookup_releases_verified_movies_waiting,
    issue_2025_lookup_releases_verified_movies_failed
);
