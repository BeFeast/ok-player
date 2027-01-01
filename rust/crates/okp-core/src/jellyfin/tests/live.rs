//! New titles come to the shelves and folders that are open (#1917). The server has its lists and
//! the connection for its events at one address, as a real one does.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tungstenite::{Message, WebSocket};

const LIBRARY: u128 = 0xa1;
const DISK: u128 = 0xb1;
const MARKED: u128 = 0x11;
const SOON: Duration = Duration::from_secs(30);

fn hex(n: u128) -> String {
    format!("{n:032x}")
}

#[derive(Default)]
struct World {
    folders: Mutex<Vec<Value>>,
    /// In the order in which they came.
    films: Mutex<Vec<Value>>,
    log: Mutex<Vec<String>>,
    peers: Mutex<Vec<WebSocket<TcpStream>>>,
    /// It does not tell its folders.
    no_folders: AtomicBool,
    /// It answers no question any more.
    silent: AtomicBool,
    /// It takes no connection for events.
    deaf: AtomicBool,
    /// The answer about its folders does not come yet.
    slow_folders: AtomicBool,
    /// It does not list films alone.
    no_films: AtomicBool,
    /// It does not tell what is begun.
    no_begun: AtomicBool,
    /// It says in which folders a title is.
    tells_folders: AtomicBool,
    /// It fails when it is asked for that.
    fails_places: AtomicBool,
    /// The library is closed to the account.
    closed: AtomicBool,
    /// The list of what is new was made, and is still on its way.
    slow_titles: AtomicBool,
    /// It does not list films and episodes together.
    no_titles: AtomicBool,
    /// This film was begun, unless it is 0.
    resumes: AtomicU64,
    stop: AtomicBool,
}

struct Fake {
    url: String,
    world: Arc<World>,
    dir: tempfile::TempDir,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.world.stop.store(true, Ordering::SeqCst);
    }
}

fn folder(n: u128, parent: u128, name: &str) -> Value {
    json!({"Id":hex(n),"ParentId":hex(parent),"Name":name,"Type":"Folder","IsFolder":true})
}

fn film(n: u128, parent: u128, name: &str) -> Value {
    json!({"Id":hex(n),"ParentId":hex(parent),"Name":name,"Type":"Movie",
        "RunTimeTicks":72_000_000_000u64,"UserData":{"PlaybackPositionTicks":0,"Played":false}})
}

fn page(rows: Vec<Value>, start: usize, limit: usize) -> Value {
    let total = rows.len();
    let rows: Vec<_> = rows.into_iter().skip(start).take(limit).collect();
    json!({"Items":rows,"TotalRecordCount":total,"StartIndex":start})
}

impl World {
    fn reply(&self, path: &str) -> Option<Value> {
        let query = |name: &str| {
            let mut parts = path.split(['?', '&']);
            parts.find_map(|part| {
                part.strip_prefix(name)?
                    .strip_prefix('=')
                    .map(str::to_owned)
            })
        };
        let number = |name: &str, usual| query(name).map_or(usual, |n| n.parse().unwrap());
        let (start, limit) = (number("startIndex", 0), number("limit", 100_000));
        if path == "/Users/AuthenticateByName" {
            return Some(json!({"User":{"Name":"Ada","Id":Uuid::from_u128(33)},
                "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"}));
        } else if path == "/Users/Me" {
            return Some(json!({"Id":Uuid::from_u128(33),"Policy":{"EnableAllFolders":true}}));
        } else if path.starts_with("/UserViews") {
            let library = json!({"Id":hex(LIBRARY),"Name":"Films","Type":"CollectionFolder","CollectionType":"movies"});
            return Some(page(vec![library], 0, 10));
        } else if path.contains("includeItemTypes=Folder") {
            while self.slow_folders.load(Ordering::SeqCst) && !self.stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            if self.no_folders.load(Ordering::SeqCst) {
                return None;
            }
            return Some(page(self.folders.lock().unwrap().clone(), start, limit));
        } else if path.starts_with("/UserItems/Resume") {
            if self.no_begun.load(Ordering::SeqCst) {
                return None;
            }
            let begun = match self.closed.load(Ordering::SeqCst) {
                true => hex(0),
                false => hex(self.resumes.load(Ordering::SeqCst).into()),
            };
            let films = self.films.lock().unwrap();
            let mut rows: Vec<_> = films
                .iter()
                .filter(|film| film["Id"] == begun)
                .cloned()
                .collect();
            for row in &mut rows {
                row["UserData"]["PlaybackPositionTicks"] = 31_200_000_000u64.into();
            }
            return Some(page(rows, 0, 10));
        } else if path.contains("/Ancestors") && self.fails_places.load(Ordering::SeqCst) {
            return None;
        } else if path.contains("/Ancestors") && self.tells_folders.load(Ordering::SeqCst) {
            return Some(json!([folder(DISK, LIBRARY, "films"),
                {"Id":hex(LIBRARY),"Name":"Films","Type":"CollectionFolder"}]));
        } else if !path.starts_with("/Items?") {
            return Some(page(Vec::new(), 0, 10));
        }
        let mut films = self.films.lock().unwrap().clone();
        if self.closed.load(Ordering::SeqCst) {
            films.clear();
        }
        if query("includeItemTypes").as_deref() == Some("Movie") {
            if self.no_films.load(Ordering::SeqCst) {
                return None;
            }
            films.retain(|film| film["Type"] == "Movie");
        } else if query("sortBy").as_deref() == Some("DateCreated")
            && self.no_titles.load(Ordering::SeqCst)
        {
            return None;
        }
        if query("sortBy").as_deref() == Some("DateCreated") {
            films.reverse();
        } else {
            // A film can have another name to be sorted by, and its row does not tell of that.
            films.sort_by_key(|film| {
                let name = film["SortName"].as_str().or(film["Name"].as_str());
                name.unwrap().to_owned()
            });
        }
        if query("enableImages").as_deref() == Some("false") {
            for film in &mut films {
                let film = film.as_object_mut().unwrap();
                film.retain(|name, _| !matches!(name.as_str(), "ImageTags" | "BackdropImageTags"));
            }
        }
        if let Some(ids) = query("ids") {
            films.retain(|film| ids.contains(film["Id"].as_str().unwrap()));
        }
        if query("sortBy").as_deref() == Some("DateCreated") {
            while self.slow_titles.load(Ordering::SeqCst) && !self.stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
        }
        Some(page(films, start, limit))
    }

    fn serve(self: &Arc<Self>, mut stream: TcpStream) {
        let mut head = [0; 11];
        while stream
            .peek(&mut head)
            .is_ok_and(|read| (1..head.len()).contains(&read))
        {}
        if head == *b"GET /socket" {
            if self.deaf.load(Ordering::SeqCst) {
                return;
            }
            let peer = tungstenite::accept(stream).unwrap();
            self.peers.lock().unwrap().push(peer);
            return;
        }
        let request = read_request(&stream);
        let path = request.line.split_whitespace().nth(1).unwrap().to_owned();
        let path = path.replace("%2C", ",");
        self.log.lock().unwrap().push(path.clone());
        while self.silent.load(Ordering::SeqCst) && !self.stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        let library = format!("parentId={}", hex(LIBRARY));
        let refused = self.closed.load(Ordering::SeqCst) && path.contains(&library);
        let (status, body) = match self.reply(&path) {
            _ if refused => (401, String::new()),
            Some(body) => (200, body.to_string()),
            None => (500, String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

impl Fake {
    fn new(films: &[(u128, &str)]) -> Self {
        let world = Arc::new(World::default());
        *world.folders.lock().unwrap() = vec![folder(DISK, 0xb0, "films"), {
            let mut folder = folder(MARKED, DISK, "Beach");
            folder["Tags"] = json!(["Adult"]);
            folder
        }];
        *world.films.lock().unwrap() = films.iter().map(|(n, name)| film(*n, DISK, name)).collect();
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
                thread::spawn(move || world.serve(stream));
            }
        });
        let dir = tempfile::tempdir().unwrap();
        Self { url, world, dir }
    }

    /// A film in a folder of its own, as programs that collect films put it there.
    fn add(&self, n: u128, name: &str, above: u128) {
        let own = n + 0x1_0000;
        let mut folders = self.world.folders.lock().unwrap();
        folders.push(folder(own, above, name));
        self.world.films.lock().unwrap().push(film(n, own, name));
    }

    fn remove(&self, n: u128) {
        self.world
            .films
            .lock()
            .unwrap()
            .retain(|film| film["Id"] != hex(n));
    }

    fn say(&self, name: &str, ids: &[u128]) {
        let ids: Vec<_> = ids.iter().copied().map(hex).collect();
        let message = json!({"MessageType":"LibraryChanged","Data":{(name):ids,"CollectionFolders":[hex(LIBRARY)]}});
        let mut peers = self.world.peers.lock().unwrap();
        let peer = peers.last_mut().expect("nobody listens");
        peer.send(Message::text(message.to_string())).unwrap();
    }

    fn connected(&self, times: usize) {
        until("a connection", || {
            self.world.peers.lock().unwrap().len() >= times
        });
    }

    fn asked(&self) -> usize {
        self.world.log.lock().unwrap().len()
    }

    fn policy(&self, client: &mut Jellyfin, live: bool, private: bool) {
        let mut asked = json!({"action":"visibility","show_adult":false,"private_libraries":[],
            "libraries":true,"private_session":private,"live":live});
        if !private {
            asked["viewing"] = json!({"directory":self.dir.path()});
        }
        good(client, asked);
        until("the folders", || {
            good(client, json!({"action":"folders"}))["folders"] == "ready"
        });
    }

    fn client(&self) -> Jellyfin {
        let mut client = Jellyfin::default();
        login(&mut client, &self.url);
        self.policy(&mut client, true, false);
        self.connected(1);
        client
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "no {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn good(client: &mut Jellyfin, asked: Value) -> Value {
    let reply = request(client, asked);
    assert!(reply["error"].is_null(), "{reply}");
    reply
}

fn grown(client: &Jellyfin, beyond: u64) {
    let news = client.news();
    until("news", || news.number() > beyond);
}

fn titles(rows: &Value) -> Vec<String> {
    let rows = rows.as_array().unwrap().iter();
    rows.map(|row| row["title"].as_str().unwrap().to_owned())
        .collect()
}

/// A folder as a shell keeps it.
struct Shell {
    rows: Vec<Value>,
    next: Option<u64>,
    since: u64,
}

impl Shell {
    fn open(client: &mut Jellyfin, pages: usize) -> Self {
        let mut shell = Self {
            rows: Vec::new(),
            next: Some(0),
            since: 0,
        };
        for _ in 0..pages {
            shell.more(client);
        }
        shell
    }

    fn more(&mut self, client: &mut Jellyfin) {
        let Some(next) = self.next else { return };
        let page =
            json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":next});
        let page = good(client, page);
        self.rows
            .extend(page["entries"].as_array().unwrap().iter().cloned());
        self.next = page["nextOffset"].as_u64();
        self.since = page["news"].as_u64().unwrap();
    }

    /// What the shell gets told, put into its rows. False when it has to read the folder again.
    fn news(&mut self, client: &mut Jellyfin) -> (Value, bool) {
        let folder = json!({"root":hex(LIBRARY),"parent":hex(LIBRARY),"since":self.since});
        let reply = good(client, json!({"action":"news","folders":[folder]}));
        if reply["reread"] != json!([]) {
            return (reply, false);
        }
        self.since = reply["news"].as_u64().unwrap();
        for folder in reply["folders"].as_array().unwrap() {
            let removed = folder["removed"].as_array().unwrap();
            self.rows.retain(|row| !removed.contains(&row["id"]));
            for new in folder["added"].as_array().unwrap() {
                let at = match new["after"].as_str() {
                    None => 0,
                    Some(after) => {
                        let place = self.rows.iter().position(|row| row["id"] == after);
                        place.expect("a row that the shell does not have") + 1
                    }
                };
                self.rows.insert(at, new["entry"].clone());
            }
            self.next = folder["nextOffset"].as_u64();
        }
        (reply, true)
    }

    fn titles(&self) -> Vec<String> {
        titles(&Value::Array(self.rows.clone()))
    }
}

fn films(client: &mut Jellyfin) -> Vec<String> {
    titles(&good(client, json!({"action":"discover"}))["items"])
}

#[test]
fn a_new_film_comes_to_home_and_to_its_library_without_another_question() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Carol"), (3, "Dora")]);
    let mut client = fake.client();
    let home = good(&mut client, json!({"action":"recent","browse":true}))["home"].clone();
    assert_eq!(titles(&home["recent"]), ["Dora", "Carol", "Anna"]);
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);

    fake.add(4, "Berta", DISK);
    let begun = Instant::now();
    fake.say("ItemsAdded", &[4]);
    grown(&client, 0);
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "{:?}",
        begun.elapsed()
    );

    // It is all here: the server may be silent now.
    fake.world.silent.store(true, Ordering::SeqCst);
    let (asked, begun) = (fake.asked(), Instant::now());
    let (reply, patched) = shell.news(&mut client);
    assert!(patched, "{reply}");
    assert!(begun.elapsed() < Duration::from_secs(1), "it waited");
    assert_eq!(fake.asked(), asked);
    assert_eq!(reply["news"], 1);
    assert_eq!(
        titles(&reply["home"]["recent"]),
        ["Berta", "Dora", "Carol", "Anna"]
    );
    assert_eq!(reply["movies"], true);
    assert!(reply["moviesFrom"].is_null());
    assert_eq!(films(&mut client), ["Anna", "Berta", "Carol", "Dora"]);
    assert_eq!(shell.titles(), ["Anna", "Berta", "Carol", "Dora"]);
    assert_eq!(shell.next, None);
    let folder = &reply["folders"][0];
    assert_eq!(
        folder["added"].as_array().unwrap().len(),
        1,
        "only the new one"
    );
    assert_eq!(folder["removed"], json!([]));

    // Nothing more to tell.
    let (reply, _) = shell.news(&mut client);
    assert!(reply["home"].is_null() && reply["movies"].is_null());
    assert_eq!(reply["folders"], json!([]));
}

#[test]
fn a_film_in_a_new_folder_inside_a_marked_one_is_never_told() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    good(&mut client, json!({"action":"movies","browse":true}));
    fake.add(5, "Secret", MARKED);
    fake.say("ItemsAdded", &[5]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
    assert!(
        reply["home"].is_null(),
        "Home did not change for the viewer"
    );
    assert_eq!(films(&mut client), ["Anna"]);
    // An open one is told all the same.
    fake.add(6, "Berta", DISK);
    fake.say("ItemsAdded", &[6]);
    grown(&client, 1);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(titles(&reply["home"]["recent"]), ["Berta", "Anna"]);
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
}

#[test]
fn nothing_is_told_while_the_folders_are_not_known() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.world.no_folders.store(true, Ordering::SeqCst);
    fake.add(5, "Secret", MARKED);
    fake.say("ItemsAdded", &[5]);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(client.news().number(), 0);
    fake.world.no_folders.store(false, Ordering::SeqCst);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
}

#[test]
fn many_films_at_once_are_one_change_and_stand_where_the_server_has_them() {
    let fake = Fake::new(&[(1, "Film 05"), (2, "Film 25"), (3, "Film 45")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    for n in (0..50).filter(|n| n % 20 != 5) {
        fake.add(0x100 + n, &format!("Film {n:02}"), DISK);
        fake.say("ItemsAdded", &[0x100 + n]);
    }
    grown(&client, 0);
    // The first of the messages may have been told before the last had come.
    thread::sleep(Duration::from_millis(2500));
    assert!(client.news().number() <= 3);
    let (reply, patched) = shell.news(&mut client);
    assert!(patched, "{reply}");
    let all: Vec<_> = (0..50).map(|n| format!("Film {n:02}")).collect();
    assert_eq!(shell.titles(), all);
    assert_eq!(films(&mut client), all);
}

#[test]
fn a_film_that_is_gone_leaves_home_and_its_library() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    fake.remove(2);
    fake.say("ItemsRemoved", &[2]);
    grown(&client, 0);
    let (reply, _) = shell.news(&mut client);
    assert_eq!(titles(&reply["home"]["recent"]), ["Carol", "Anna"]);
    assert_eq!(shell.titles(), ["Anna", "Carol"]);
    assert_eq!(films(&mut client), ["Anna", "Carol"]);
    let gone = request(&mut client, json!({"action":"row","id":hex(2)}));
    assert!(gone["error"].is_string(), "{gone}");
}

#[test]
fn a_film_that_got_another_name_moves_and_is_named_anew() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.world.films.lock().unwrap()[0]["Name"] = "Zoe".into();
    fake.say("ItemsUpdated", &[1]);
    grown(&client, 0);
    shell.news(&mut client);
    assert_eq!(shell.titles(), ["Berta", "Carol", "Zoe"]);
}

fn long() -> Vec<(u128, String)> {
    (0..50)
        .map(|n| (0x200 + n, format!("Film {:03}", n * 10)))
        .collect()
}

fn fake_with(films: &[(u128, String)]) -> Fake {
    let films: Vec<_> = films.iter().map(|(n, name)| (*n, name.as_str())).collect();
    Fake::new(&films)
}

#[test]
fn a_library_that_is_read_in_part_goes_on_without_a_gap_or_a_double() {
    let fake = fake_with(&long());
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    assert_eq!((shell.rows.len(), shell.next), (36, Some(36)));
    fake.add(0x301, "Film 015", DISK); // among those that were read
    fake.add(0x302, "Film 455", DISK); // behind them
    fake.remove(0x203);
    fake.say("ItemsAdded", &[0x301, 0x302]);
    grown(&client, 0);
    let (reply, patched) = shell.news(&mut client);
    assert!(patched, "{reply}");
    assert!(!reply.to_string().contains(&hex(0x302)), "not read yet");
    shell.more(&mut client);
    let mut all: Vec<_> = long().into_iter().map(|(_, name)| name).collect();
    all.extend(["Film 015".to_owned(), "Film 455".to_owned()]);
    all.retain(|name| name != "Film 030");
    all.sort();
    assert_eq!(shell.titles(), all);
    assert_eq!(shell.next, None);
}

#[test]
fn a_page_that_was_read_between_the_change_and_its_news_is_read_again() {
    let fake = fake_with(&long());
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.add(0x301, "Film 015", DISK);
    fake.say("ItemsAdded", &[0x301]);
    grown(&client, 0);
    shell.more(&mut client);
    let (reply, patched) = shell.news(&mut client);
    assert!(!patched, "{reply}");
    let shell = Shell::open(&mut client, 2);
    assert_eq!(shell.rows.len(), 51);
}

#[test]
fn all_films_that_are_read_in_part_are_read_again() {
    let fake = fake_with(&long());
    let mut client = fake.client();
    good(&mut client, json!({"action":"movies","browse":true}));
    fake.add(0x301, "Film 015", DISK);
    fake.say("ItemsAdded", &[0x301]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(
        (&reply["movies"], &reply["moviesFrom"]),
        (&json!(true), &json!(0))
    );
}

#[test]
fn what_came_while_the_connection_was_lost_is_there_afterwards() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    fake.world.deaf.store(true, Ordering::SeqCst);
    fake.world.peers.lock().unwrap().clear();
    fake.add(2, "Berta", DISK);
    fake.world.deaf.store(false, Ordering::SeqCst);
    client.news().network_changed();
    grown(&client, 0);
    let (reply, _) = shell.news(&mut client);
    assert_eq!(titles(&reply["home"]["recent"]), ["Berta", "Anna"]);
    assert_eq!(shell.titles(), ["Anna", "Berta"]);
}

/// The connection is lost while `change` happens, and comes back.
fn while_away(fake: &Fake, client: &Jellyfin, change: impl FnOnce(&mut Vec<Value>)) {
    let connections = fake.world.peers.lock().unwrap().len();
    change(&mut fake.world.films.lock().unwrap());
    client.news().network_changed();
    fake.connected(connections + 1);
}

#[test]
fn a_film_that_was_renamed_while_the_connection_was_lost_is_named_anew() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol"), (4, "Dora")]);
    fake.world.films.lock().unwrap()[2]["ImageTags"] = json!({"Primary":"old"});
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    let before = shell.rows.clone();
    while_away(&fake, &client, |films| {
        films[1]["Name"] = "Bertha".into();
        films[2]["ImageTags"] = json!({"Primary":"new"});
    });
    grown(&client, 0);
    let (reply, patched) = shell.news(&mut client);
    assert!(patched, "{reply}");
    assert_eq!(shell.titles(), ["Anna", "Bertha", "Carol", "Dora"]);
    assert_eq!(films(&mut client), ["Anna", "Bertha", "Carol", "Dora"]);
    let cover = |rows: &[Value]| rows[2]["video"]["artworkTag"].clone();
    assert!(cover(&before).is_string());
    assert_ne!(
        cover(&shell.rows),
        cover(&before),
        "the cover is the old one"
    );
    // The others stay as they are, and no list begins anew.
    assert!(reply["moviesFrom"].is_null(), "{reply}");
    assert_eq!(reply["folders"][0]["removed"], json!([hex(2), hex(3)]));
    assert_eq!((&shell.rows[0], &shell.rows[3]), (&before[0], &before[3]));
}

#[test]
fn no_title_is_read_again_when_nothing_changed_while_the_connection_was_lost() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    for film in fake.world.films.lock().unwrap().iter_mut() {
        film["ImageTags"] = json!({"Primary":"cover","Thumb":"wide","Logo":"none of ours"});
        film["BackdropImageTags"] = json!(["first", "second"]);
    }
    let mut client = fake.client();
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    let asked_with = |ids: &str| {
        let log = fake.world.log.lock().unwrap();
        log.iter().filter(|path| path.contains(ids)).count()
    };
    let orders = || asked_with("limit=1000");
    // Once as it was read, and once after a change was put in.
    for (name, expected) in [(None, 0), (Some("Bertha"), 1)] {
        if let Some(name) = name {
            let (number, asked) = (client.news().number(), orders());
            while_away(&fake, &client, |films| films[1]["Name"] = name.into());
            grown(&client, number);
            shell.news(&mut client);
            assert_eq!(shell.titles(), ["Anna", "Bertha", "Carol"]);
            assert_eq!(orders(), asked + 2, "the order of each list once");
        }
        let (number, asked) = (client.news().number(), orders());
        let read = asked_with("&ids=") + asked_with("?ids=");
        while_away(&fake, &client, |_| {});
        until("both orders", || orders() == asked + 2);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(orders(), asked + 2);
        assert_eq!(asked_with("&ids=") + asked_with("?ids="), read);
        assert_eq!(client.news().number(), number, "nothing is told");
        assert_eq!(number, expected);
    }
}

#[test]
fn a_folder_that_a_shell_did_not_name_keeps_its_news() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    for (n, name) in [(2, "Berta"), (3, "Carol")] {
        let before = client.news().number();
        fake.add(n, name, DISK);
        fake.say("ItemsAdded", &[n]);
        grown(&client, before);
        good(&mut client, json!({"action":"news"})); // about another page
    }
    let (reply, patched) = shell.news(&mut client);
    assert!(patched, "{reply}");
    assert_eq!(shell.titles(), ["Anna", "Berta", "Carol"]);
    shell.since += 7;
    let (reply, patched) = shell.news(&mut client);
    assert!(!patched, "nobody knows this number: {reply}");
}

#[test]
fn a_private_session_and_another_policy_end_it_and_the_number_stays() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.add(2, "Berta", DISK);
    fake.say("ItemsAdded", &[2]);
    grown(&client, 0);
    let number = client.news().number();
    fake.policy(&mut client, true, true);
    let connections = fake.world.peers.lock().unwrap().len();
    let mut old = fake.world.peers.lock().unwrap().pop().unwrap();
    while old.read().is_ok() {}
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(fake.world.peers.lock().unwrap().len(), connections - 1);
    assert_eq!(client.news().number(), number);
    let (_, patched) = shell.news(&mut client);
    assert!(!patched, "these rows are of another policy");
    // And back.
    fake.policy(&mut client, true, false);
    fake.connected(connections);
    good(&mut client, json!({"action":"logout"}));
    assert_eq!(client.news().number(), number);
}

#[test]
fn a_shell_that_does_not_ask_for_it_gets_nothing_new() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = Jellyfin::default();
    login(&mut client, &fake.url);
    fake.policy(&mut client, false, false);
    let children = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY)});
    assert!(good(&mut client, children)["news"].is_null());
    let movies = good(&mut client, json!({"action":"movies","browse":true}));
    assert!(movies["rows"].is_null());
    thread::sleep(Duration::from_millis(300));
    assert!(fake.world.peers.lock().unwrap().is_empty());
}

#[test]
fn a_season_that_was_just_added_does_not_push_the_newest_films_off_home() {
    let fake = Fake::new(&[(1, "Zoe"), (2, "Anna")]);
    let mut client = fake.client();
    let recent = json!({"action":"recent","browse":true,"films":true});
    let home = good(&mut client, recent)["home"].clone();
    assert_eq!(titles(&home["films"]), ["Anna", "Zoe"], "the newest first");
    for n in 0..40 {
        let mut episode = film(0x400 + n, DISK, &format!("Episode {n}"));
        episode["Type"] = "Episode".into();
        fake.world.films.lock().unwrap().push(episode);
    }
    fake.say("ItemsAdded", &[0x400]);
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert!(!home["recent"].to_string().contains("Anna"));
    assert_eq!(titles(&home["films"]), ["Anna", "Zoe"]);
    let before = client.news().number();
    fake.add(3, "Berta", DISK);
    fake.say("ItemsAdded", &[3]);
    grown(&client, before);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(titles(&home["films"]), ["Berta", "Anna", "Zoe"]);
}

#[test]
fn a_film_that_is_continued_is_not_among_the_newest_as_well() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    let mut client = fake.client();
    fake.world.resumes.store(2, Ordering::SeqCst);
    good(&mut client, json!({"action":"resume","browse":true}));
    let recent = json!({"action":"recent","browse":true,"films":true});
    let home = good(&mut client, recent)["home"].clone();
    assert_eq!(titles(&home["continuing"]), ["Berta"]);
    assert_eq!(titles(&home["films"]), ["Anna"]);
    let plain = good(&mut client, json!({"action":"home"}));
    assert_eq!(titles(&plain["home"]["films"]), ["Anna"]);
}

const NEWEST: &str = r#"{"action":"recent","browse":true,"films":true}"#;

fn newest(client: &mut Jellyfin) -> Value {
    good(client, serde_json::from_str(NEWEST).unwrap())
}

/// Signed in, and the folders may not be known yet.
fn just_signed_in(fake: &Fake) -> Jellyfin {
    let mut client = Jellyfin::default();
    login(&mut client, &fake.url);
    good(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[],"libraries":true,
            "live":true,"check_folders":true,"viewing":{"directory":fake.dir.path()}}),
    );
    client
}

#[test]
fn a_film_in_a_marked_folder_is_not_among_the_newest_ones() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", MARKED);
    let mut client = fake.client();
    let reply = newest(&mut client);
    assert_eq!(titles(&reply["home"]["films"]), ["Anna"]);
    assert!(!reply["home"].to_string().contains("Secret"), "{reply}");
    // And one that comes later, while the page is open.
    fake.add(6, "Hidden too", MARKED);
    fake.say("ItemsAdded", &[6]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert!(!reply.to_string().contains("Hidden"), "{reply}");
    let home = good(&mut client, json!({"action":"home"}));
    assert_eq!(titles(&home["home"]["films"]), ["Anna"]);
}

#[test]
fn no_newest_film_is_shown_before_its_folder_is_known() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", MARKED);
    fake.world.slow_folders.store(true, Ordering::SeqCst);
    let mut client = just_signed_in(&fake);
    let reply = newest(&mut client);
    assert_eq!(
        reply["home"]["films"],
        json!([]),
        "the answer is on its way"
    );
    assert!(!reply["items"].to_string().contains("Secret"), "{reply}");
    // The server does not tell its folders at all.
    fake.world.no_folders.store(true, Ordering::SeqCst);
    fake.world.slow_folders.store(false, Ordering::SeqCst);
    until("the refusal", || {
        good(&mut client, json!({"action":"folders"}))["folders"] == "later"
    });
    let reply = newest(&mut client);
    assert!(!reply.to_string().contains("Secret"), "{reply}");
    // Now it does.
    fake.world.no_folders.store(false, Ordering::SeqCst);
    until("the folders", || {
        good(&mut client, json!({"action":"folders","retry":true}))["folders"] == "ready"
    });
    let home = good(&mut client, json!({"action":"home"}));
    assert_eq!(titles(&home["home"]["films"]), ["Anna"]);
}

#[test]
fn a_private_session_has_the_newest_films_and_no_marked_one_or_place() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", MARKED);
    fake.world.resumes.store(1, Ordering::SeqCst);
    let mut client = fake.client();
    fake.policy(&mut client, true, true);
    good(&mut client, json!({"action":"resume","browse":true}));
    let reply = newest(&mut client);
    assert_eq!(reply["home"]["continuing"], json!([]));
    assert_eq!(titles(&reply["home"]["films"]), ["Anna"]);
    assert!(!reply.to_string().contains("Secret"), "{reply}");
    let place = &reply["home"]["films"][0]["position"];
    assert!(place.is_null() || *place == 0.0, "{place}");
}

/// The marks are not asked for then. A server that tells them all the same does not bring them back.
#[test]
fn a_private_session_shows_no_marks_that_the_server_tells_unasked() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.world.films.lock().unwrap()[0]["UserData"] = json!({"PlaybackPositionTicks":80_000_000u64,
        "Played":true,"PlayCount":1,"IsFavorite":true,"LastPlayedDate":"2026-01-01T00:00:00Z"});
    let mut client = fake.client();
    let film = newest(&mut client)["home"]["films"][0].clone();
    assert_eq!(film["position"], 8.0, "{film}");
    assert_eq!(film["played"], true, "{film}");

    fake.policy(&mut client, true, true);
    let reply = newest(&mut client);
    let plain = good(&mut client, json!({"action":"home"}));
    for shelf in [
        &reply["items"],
        &reply["home"]["films"],
        &reply["home"]["recent"],
        &plain["home"]["films"],
    ] {
        assert_eq!(titles(shelf), ["Anna"]);
        let film = &shelf[0];
        assert_eq!(film["position"], 0.0, "{film}");
        assert_eq!(film["progress"], 0.0, "{film}");
        for mark in ["played", "lastPlayed", "favorite"] {
            assert!(film[mark].is_null(), "{mark}: {film}");
        }
    }
}

#[test]
fn newest_films_that_do_not_come_take_nothing_away() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    newest(&mut client);
    fake.world.no_films.store(true, Ordering::SeqCst);
    let reply = newest(&mut client);
    assert_eq!(reply["filmsMissing"], true);
    assert_eq!(titles(&reply["home"]["films"]), ["Anna"]);
    assert_eq!(titles(&reply["home"]["continuing"]), ["Berta"]);
    // A new film waits until the server lists it, and is told then.
    fake.add(3, "Carol", DISK);
    fake.say("ItemsAdded", &[3]);
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(client.news().number(), 0);
    fake.world.no_films.store(false, Ordering::SeqCst);
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(titles(&home["films"]), ["Carol", "Anna"]);
}

/// The folder of film 5 gets the label while its film is on Home.
#[test]
fn a_folder_that_is_marked_while_its_film_is_on_home_takes_it_away_and_says_so() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", DISK);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    let known = good(&mut client, json!({"action":"folders"}))["hiddenSet"].clone();
    fake.world.folders.lock().unwrap().last_mut().unwrap()["Tags"] = json!(["Adult"]);
    fake.say("ItemsUpdated", &[5 + 0x1_0000]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(titles(&reply["home"]["recent"]), ["Anna"]);
    assert!(
        reply["hiddenSet"].is_u64() && reply["hiddenSet"] != known,
        "{reply}"
    );
    let again = good(&mut client, json!({"action":"news"}));
    assert!(
        again["hiddenSet"].is_null() && again["home"].is_null(),
        "{again}"
    );
}

#[test]
fn a_film_that_is_only_among_the_newest_films_and_gets_the_label_leaves_home() {
    let fake = Fake::new(&[(1, "Zoe"), (2, "Anna")]);
    for n in 0..40 {
        let mut episode = film(0x400 + n, DISK, &format!("Episode {n}"));
        episode["Type"] = "Episode".into();
        fake.world.films.lock().unwrap().push(episode);
    }
    let mut client = fake.client();
    let recent = json!({"action":"recent","browse":true,"films":true});
    let home = good(&mut client, recent)["home"].clone();
    assert_eq!(titles(&home["films"]), ["Anna", "Zoe"]);
    fake.world.films.lock().unwrap()[0]["Tags"] = json!(["Adult"]);
    fake.say("ItemsUpdated", &[1]);
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(titles(&home["films"]), ["Anna"]);
}

#[test]
fn a_film_that_gets_the_label_leaves_the_list_of_all_films() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"movies","browse":true}));
    assert_eq!(films(&mut client), ["Anna", "Berta"]);
    fake.world.films.lock().unwrap()[1]["Tags"] = json!(["Adult"]);
    fake.say("ItemsUpdated", &[2]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert!(reply["moviesFrom"].is_null(), "{reply}");
    assert_eq!(films(&mut client), ["Anna"]);
}

#[test]
fn a_folder_whose_order_cannot_be_told_does_not_stop_the_news() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    let twice = fake.world.films.lock().unwrap()[0].clone();
    fake.world.films.lock().unwrap().push(twice);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    fake.add(3, "Carol", DISK);
    fake.say("ItemsAdded", &[3]);
    grown(&client, 0);
    let (reply, patched) = shell.news(&mut client);
    assert!(!patched, "the folder is read again: {reply}");
    assert!(
        reply["home"]["recent"].to_string().contains("Carol"),
        "{reply}"
    );
}

#[test]
fn an_address_in_capitals_gets_the_news_as_well() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = Jellyfin::default();
    login(&mut client, &fake.url.replace("http://", "HTTP://"));
    fake.policy(&mut client, true, false);
    fake.connected(1);
}

/// The virtual view of all folders has the libraries themselves as its rows.
#[test]
fn a_library_that_changes_among_the_rows_of_a_view_stays_open() {
    let fake = Fake::new(&[(1, "Anna")]);
    let library =
        json!({"Id":hex(LIBRARY),"Name":"Films","Type":"CollectionFolder","IsFolder":true});
    fake.world.films.lock().unwrap().push(library);
    let mut client = Jellyfin::default();
    login(&mut client, &fake.url);
    let policy = json!({"action":"visibility","show_adult":false,"private_libraries":[hex(0xa9)],
        "libraries":true,"private_session":false,"live":true,"viewing":{"directory":fake.dir.path()}});
    good(&mut client, policy);
    until("the folders", || {
        good(&mut client, json!({"action":"folders"}))["folders"] == "ready"
    });
    fake.connected(1);
    let mut shell = Shell::open(&mut client, 1);
    fake.say("ItemsUpdated", &[LIBRARY]);
    grown(&client, 0);
    shell.news(&mut client);
    Shell::open(&mut client, 1); // which was refused after that
}

#[test]
fn titles_that_do_not_come_leave_the_newest_films_on_home() {
    let fake = Fake::new(&[(1, "Zoe"), (2, "Anna")]);
    let mut client = fake.client();
    fake.world.no_titles.store(true, Ordering::SeqCst);
    let recent = json!({"action":"recent","browse":true,"films":true});
    let reply = good(&mut client, recent);
    assert_eq!(titles(&reply["home"]["films"]), ["Anna", "Zoe"]);
    assert_eq!(reply["filmsMissing"], true, "it is asked again later");
}

/// Its file is replaced by a better one: the server gives it another number and keeps its place.
#[test]
fn a_begun_film_with_another_file_goes_on_from_home() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    let home = good(&mut client, json!({"action":"recent","browse":true}))["home"].clone();
    assert_eq!(home["continuing"][0]["id"], hex(2));
    fake.remove(2);
    fake.world
        .films
        .lock()
        .unwrap()
        .push(film(9, DISK, "Berta"));
    fake.world.resumes.store(9, Ordering::SeqCst);
    let message = json!({"MessageType":"LibraryChanged","Data":{"ItemsRemoved":[hex(2)],
        "ItemsAdded":[hex(9)],"CollectionFolders":[hex(LIBRARY)]}});
    let peer = Message::text(message.to_string());
    fake.world
        .peers
        .lock()
        .unwrap()
        .last_mut()
        .unwrap()
        .send(peer)
        .unwrap();
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(home["continuing"][0]["id"], hex(9), "{home}");
    assert_eq!(home["continuing"].as_array().unwrap().len(), 1);
}

#[test]
fn a_page_after_a_folder_was_forgotten_gives_no_row_twice() {
    let films: Vec<_> = (0..90)
        .map(|n| (0x100 + n, format!("Film {n:02}")))
        .collect();
    let fake = fake_with(&films);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 2);
    // The order is another one, so the shell is to read it again, and that fails.
    fake.world.films.lock().unwrap()[3]["SortName"] = "Film 70 b".into();
    fake.say("ItemsAdded", &[0x999]);
    grown(&client, 0);
    let (_, patched) = shell.news(&mut client);
    assert!(!patched);
    shell.more(&mut client);
    let before = client.news().number();
    fake.add(0x500, "Film 00 b", DISK);
    fake.say("ItemsAdded", &[0x500]);
    grown(&client, before);
    let (reply, patched) = shell.news(&mut client);
    assert!(!patched, "{reply}");
}

#[test]
fn no_connection_while_the_viewer_is_private_and_what_was_missed_comes_afterwards() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    client.news().rest(true);
    until("the end of the connection", || {
        let mut peers = fake.world.peers.lock().unwrap();
        hung_up(peers.last_mut().unwrap())
    });
    fake.add(2, "Berta", DISK);
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(fake.world.peers.lock().unwrap().len(), 1, "it came back");
    assert_eq!(client.news().number(), 0);
    client.news().rest(false);
    fake.connected(2);
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(titles(&home["recent"]), ["Berta", "Anna"]);
}

/// Whether the player has closed the connection. This never waits long.
fn hung_up(peer: &mut WebSocket<TcpStream>) -> bool {
    let wait = Some(Duration::from_millis(20));
    peer.get_ref().set_read_timeout(wait).unwrap();
    match peer.read() {
        Ok(_) => false,
        Err(tungstenite::Error::Io(error)) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        Err(_) => true,
    }
}

#[test]
fn what_is_hidden_now_is_told_although_the_server_lists_nothing() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", DISK);
    let mut client = fake.client();
    good(
        &mut client,
        json!({"action":"recent","browse":true,"films":true}),
    );
    Shell::open(&mut client, 1);
    for flag in [&fake.world.no_titles, &fake.world.no_films] {
        flag.store(true, Ordering::SeqCst);
    }
    fake.world.folders.lock().unwrap().last_mut().unwrap()["Tags"] = json!(["Adult"]);
    fake.say("ItemsUpdated", &[5 + 0x1_0000]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(titles(&reply["home"]["recent"]), ["Anna"], "{reply}");
    assert!(reply["hiddenSet"].is_u64());
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
}

/// The server says that the old file is gone before it says that the new one is there.
#[test]
fn a_begun_film_whose_new_file_is_told_later_goes_on_from_home() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.remove(2);
    fake.world.resumes.store(0, Ordering::SeqCst);
    fake.say("ItemsRemoved", &[2]);
    grown(&client, 0);
    let before = client.news().number();
    fake.world
        .films
        .lock()
        .unwrap()
        .push(film(9, DISK, "Berta"));
    fake.world.resumes.store(9, Ordering::SeqCst);
    fake.say("ItemsAdded", &[9]);
    grown(&client, before);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(home["continuing"][0]["id"], hex(9), "{home}");
}

#[test]
fn a_title_that_stayed_when_its_list_did_not_come_is_still_followed() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut episode = film(7, DISK, "Pilot");
    episode["Type"] = "Episode".into();
    fake.world.films.lock().unwrap().push(episode);
    let mut client = fake.client();
    let recent = json!({"action":"recent","browse":true,"films":true});
    good(&mut client, recent.clone());
    fake.world.no_titles.store(true, Ordering::SeqCst);
    good(&mut client, recent);
    fake.world.no_titles.store(false, Ordering::SeqCst);
    fake.world.films.lock().unwrap()[1]["Name"] = "The Pilot".into();
    fake.say("ItemsUpdated", &[7]);
    grown(&client, 0);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert!(home["recent"].to_string().contains("The Pilot"), "{home}");
}

#[test]
fn a_change_that_nobody_has_taken_yet_is_not_lost_by_the_next_one() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.world.films.lock().unwrap()[1]["Name"] = "Bertha".into();
    fake.say("ItemsUpdated", &[2]);
    grown(&client, 0);
    let before = client.news().number();
    fake.add(4, "Dora", DISK);
    fake.say("ItemsAdded", &[4]);
    grown(&client, before);
    shell.news(&mut client);
    assert_eq!(shell.titles(), ["Anna", "Bertha", "Carol", "Dora"]);
}

/// Two films of a library, one of them begun, and the library is closed to the account.
fn closes(fake: &Fake, client: &mut Jellyfin) -> Value {
    fake.world.closed.store(true, Ordering::SeqCst);
    let page = json!({"action":"children","root":hex(LIBRARY),"parent":hex(LIBRARY),"offset":0});
    let refusal = request(client, page);
    assert_eq!(refusal["accessDenied"], true, "{refusal}");
    refusal
}

#[test]
fn a_library_that_is_closed_takes_its_titles_off_every_shelf() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    let home = good(&mut client, json!({"action":"recent","browse":true}))["home"].clone();
    assert!(home.to_string().contains("Berta"));
    let refusal = closes(&fake, &mut client);
    assert!(refusal["home"].is_object(), "{refusal}");
    for name in ["Anna", "Berta"] {
        assert!(!refusal.to_string().contains(name), "{refusal}");
    }
    for id in [1, 2] {
        let row = request(&mut client, json!({"action":"row","id":hex(id)}));
        assert!(row["error"].is_string(), "{row}");
    }
    // Open again, and read again.
    fake.world.closed.store(false, Ordering::SeqCst);
    good(&mut client, json!({"action":"resume","browse":true}));
    let home = good(&mut client, json!({"action":"recent","browse":true}))["home"].clone();
    assert!(home.to_string().contains("Anna") && home.to_string().contains("Berta"));
}

#[test]
fn a_list_from_before_a_library_was_closed_does_not_bring_it_back() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.world.slow_titles.store(true, Ordering::SeqCst);
    let lists = || {
        let log = fake.world.log.lock().unwrap();
        log.iter()
            .filter(|line| line.contains("DateCreated"))
            .count()
    };
    let before = lists();
    fake.add(2, "Berta", DISK);
    fake.say("ItemsAdded", &[2]);
    until("the question", || lists() > before);
    thread::sleep(Duration::from_millis(100)); // the answer is made by now
    closes(&fake, &mut client);
    fake.world.slow_titles.store(false, Ordering::SeqCst);
    for _ in 0..50 {
        let reply = good(&mut client, json!({"action":"news"}));
        let text = reply.to_string();
        assert!(!text.contains("Anna") && !text.contains("Berta"), "{reply}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_begun_film_comes_back_although_the_server_failed_once() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.remove(2);
    fake.world.resumes.store(0, Ordering::SeqCst);
    fake.say("ItemsRemoved", &[2]);
    grown(&client, 0);
    fake.world.no_begun.store(true, Ordering::SeqCst);
    fake.world
        .films
        .lock()
        .unwrap()
        .push(film(9, DISK, "Berta"));
    fake.world.resumes.store(9, Ordering::SeqCst);
    fake.say("ItemsAdded", &[9]);
    thread::sleep(Duration::from_millis(1000)); // it has asked and was refused
    fake.world.no_begun.store(false, Ordering::SeqCst);
    until("the film", || {
        good(&mut client, json!({"action":"news"}));
        let home = good(&mut client, json!({"action":"recent","browse":true}))["home"].clone();
        home["continuing"][0]["id"] == hex(9)
    });
}

#[test]
fn a_film_that_went_and_came_back_before_anybody_looked_is_named_anew() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.remove(2);
    fake.say("ItemsRemoved", &[2]);
    grown(&client, 0);
    let before = client.news().number();
    fake.world
        .films
        .lock()
        .unwrap()
        .push(film(2, DISK, "Bertha"));
    fake.say("ItemsAdded", &[2]);
    grown(&client, before);
    shell.news(&mut client);
    assert_eq!(shell.titles(), ["Anna", "Bertha", "Carol"]);
}

#[test]
fn a_film_that_is_replaced_under_its_number_in_one_go_is_named_anew() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta"), (3, "Carol")]);
    let mut client = fake.client();
    let mut shell = Shell::open(&mut client, 1);
    fake.world.films.lock().unwrap()[1]["Name"] = "Bertha".into();
    fake.say("ItemsRemoved", &[2]);
    fake.say("ItemsAdded", &[2]);
    grown(&client, 0);
    shell.news(&mut client);
    assert_eq!(shell.titles(), ["Anna", "Bertha", "Carol"]);
}

#[test]
fn a_begun_film_is_waited_for_although_another_one_came_first() {
    let fake = Fake::new(&[(1, "Anna"), (2, "Berta")]);
    fake.world.resumes.store(2, Ordering::SeqCst);
    let mut client = fake.client();
    good(&mut client, json!({"action":"resume","browse":true}));
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.remove(2);
    fake.world.resumes.store(0, Ordering::SeqCst);
    fake.say("ItemsRemoved", &[2]);
    grown(&client, 0);
    let before = client.news().number();
    fake.add(3, "Carol", DISK);
    fake.say("ItemsAdded", &[3]);
    grown(&client, before);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(home["continuing"], json!([]), "{home}");
    let before = client.news().number();
    fake.add(9, "Berta", DISK);
    fake.world.resumes.store(9, Ordering::SeqCst);
    fake.say("ItemsAdded", &[9]);
    grown(&client, before);
    let home = good(&mut client, json!({"action":"news"}))["home"].clone();
    assert_eq!(home["continuing"][0]["id"], hex(9), "{home}");
}

/// A reading that was given up had the new list of folders already.
#[test]
fn folders_that_somebody_else_learned_of_are_told_all_the_same() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", DISK);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    let known = good(&mut client, json!({"action":"folders"}))["hiddenSet"].clone();
    assert_ne!(known, 0);
    fake.world.folders.lock().unwrap().last_mut().unwrap()["Tags"] = json!(["Adult"]);
    let Session::Ready(server) = &client.session else {
        panic!("not signed in");
    };
    let server = Arc::clone(server);
    let folders = Arc::clone(server.visibility().unwrap().folders());
    folders
        .refresh_in_turn(&server, Duration::from_secs(5))
        .unwrap();
    assert_ne!(known, folders.set());
    fake.world.no_titles.store(true, Ordering::SeqCst);
    fake.say("ItemsUpdated", &[1]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(reply["hiddenSet"], folders.set(), "{reply}");
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
}

#[test]
fn a_library_that_is_closed_takes_its_titles_out_of_searches_and_of_all_films() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.world.tells_folders.store(true, Ordering::SeqCst);
    for read in [
        json!({"action":"search","browse":true,"query":"Anna"}),
        json!({"action":"movies","browse":true}),
    ] {
        let mut client = fake.client();
        let found = good(&mut client, read.clone());
        assert!(found.to_string().contains("Anna"), "{found}");
        good(&mut client, json!({"action":"row","id":hex(1)}));
        closes(&fake, &mut client);
        let row = request(&mut client, json!({"action":"row","id":hex(1)}));
        assert!(row["error"].is_string(), "{read}: {row}");
        if read["action"] == "movies" {
            assert!(client.news().number() > 0);
            let reply = good(&mut client, json!({"action":"news"}));
            assert_eq!(reply["moviesFrom"], 0, "{reply}");
        }
        // Open again, and read again.
        fake.world.closed.store(false, Ordering::SeqCst);
        good(&mut client, read);
        good(&mut client, json!({"action":"row","id":hex(1)}));
    }
}

/// The window has no list of folders so far, and the reading that learned the first one was given up.
#[test]
fn a_first_list_of_folders_that_nobody_told_is_told_with_the_next_news() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.add(5, "Secret", DISK);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    fake.world.folders.lock().unwrap().last_mut().unwrap()["Tags"] = json!(["Adult"]);
    let Session::Ready(server) = &client.session else {
        panic!("not signed in");
    };
    let server = Arc::clone(server);
    let folders = Arc::clone(server.visibility().unwrap().folders());
    // The first one may only wait for a question from before the folder was marked.
    for _ in 0..2 {
        folders
            .refresh_in_turn(&server, Duration::from_secs(5))
            .unwrap();
    }
    assert_ne!(folders.set(), 0);
    client.libraries.lists.told_hidden(0); // signing in has told one
    fake.world.no_titles.store(true, Ordering::SeqCst);
    fake.say("ItemsUpdated", &[1]);
    grown(&client, 0);
    let reply = good(&mut client, json!({"action":"news"}));
    assert_eq!(reply["hiddenSet"], folders.set(), "{reply}");
    assert!(!reply.to_string().contains(&hex(5)), "{reply}");
}

#[test]
fn another_order_of_all_films_does_not_bring_a_closed_library_back() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"movies","browse":true}));
    let sorted = json!({"action":"discover"});
    let before = good(&mut client, sorted.clone());
    assert!(before.to_string().contains("Anna"), "{before}");
    closes(&fake, &mut client);
    let after = request(&mut client, sorted.clone());
    assert!(!after.to_string().contains("Anna"), "{after}");
    // Open again, and read again.
    fake.world.closed.store(false, Ordering::SeqCst);
    good(&mut client, json!({"action":"movies","browse":true}));
    assert!(good(&mut client, sorted).to_string().contains("Anna"));
}

#[test]
fn history_does_not_bring_a_closed_library_back_to_a_search() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.world.tells_folders.store(true, Ordering::SeqCst);
    let mut client = fake.client();
    let found = json!({"action":"search","browse":true,"query":"Anna"});
    good(&mut client, found.clone());
    let history = json!({"action":"history"});
    let before = request(&mut client, history.clone());
    assert!(
        before["searchItems"].to_string().contains("Anna"),
        "{before}"
    );
    closes(&fake, &mut client);
    let after = request(&mut client, history.clone());
    assert_eq!(after["searchItems"], json!([]), "{after}");
    // Open again, and searched again.
    fake.world.closed.store(false, Ordering::SeqCst);
    good(&mut client, found);
    let again = request(&mut client, history);
    assert!(again["searchItems"].to_string().contains("Anna"), "{again}");
}

/// A new title passes the checks of an ordinary list (#1919, #1947), and waits for them.
#[test]
fn a_new_title_is_told_only_when_an_ordinary_list_would_show_it() {
    let fake = Fake::new(&[(1, "Anna")]);
    let mut client = fake.client();
    good(&mut client, json!({"action":"recent","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    assert_eq!(shell.titles(), ["Anna"]);
    // Two albums, each under its artist. One artist is in the marked folder.
    let album = |n: u128, artist: u128, above: u128, name: &str| {
        let mut row = folder(artist, above, name);
        row["Type"] = "MusicArtist".into();
        fake.world.folders.lock().unwrap().push(row);
        let mut album = folder(n, artist, name);
        album["Type"] = "MusicAlbum".into();
        fake.world.films.lock().unwrap().push(album);
    };
    fake.world.no_folders.store(true, Ordering::SeqCst);
    album(5, 0x55, MARKED, "Secret songs");
    album(6, 0x66, DISK, "Open songs");
    fake.say("ItemsAdded", &[5, 6]);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(client.news().number(), 0, "its folders are not known yet");
    let (reply, fits) = shell.news(&mut client);
    assert!(fits && !reply.to_string().contains("songs"), "{reply}");

    fake.world.no_folders.store(false, Ordering::SeqCst);
    until("the open album", || {
        let (reply, fits) = shell.news(&mut client);
        assert!(!reply.to_string().contains("Secret"), "{reply}");
        if !fits {
            shell = Shell::open(&mut client, 1);
        }
        shell.titles() == ["Anna", "Open songs"]
    });
}

/// The server failed when it was asked where the new film is.
#[test]
fn a_new_film_whose_place_is_not_told_is_asked_for_again() {
    let fake = Fake::new(&[(1, "Anna")]);
    fake.world.tells_folders.store(true, Ordering::SeqCst);
    let mut client = fake.client();
    let policy = json!({"action":"visibility","show_adult":false,"private_libraries":[hex(0xa9)],
        "libraries":true,"private_session":false,"live":true,"viewing":{"directory":fake.dir.path()}});
    good(&mut client, policy);
    until("the folders", || {
        good(&mut client, json!({"action":"folders"}))["folders"] == "ready"
    });
    fake.connected(2);
    good(&mut client, json!({"action":"recent","browse":true}));
    good(&mut client, json!({"action":"movies","browse":true}));
    let mut shell = Shell::open(&mut client, 1);
    assert_eq!(shell.titles(), ["Anna"]);

    fake.world.fails_places.store(true, Ordering::SeqCst);
    fake.add(5, "Berta", DISK);
    fake.say("ItemsAdded", &[5]);
    thread::sleep(Duration::from_millis(1500));
    let (reply, fits) = shell.news(&mut client);
    assert!(fits && !reply.to_string().contains(&hex(5)), "{reply}");
    assert!(reply["movies"].is_null(), "{reply}");

    fake.world.fails_places.store(false, Ordering::SeqCst);
    until("the film in its folder", || {
        let (_, fits) = shell.news(&mut client);
        assert!(fits, "the folder can be patched");
        shell.titles() == ["Anna", "Berta"]
    });
    assert_eq!(films(&mut client), ["Anna", "Berta"]);
}
