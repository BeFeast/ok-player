//! A film a song parked comes back, and the films left in the middle are listed (#1585): the
//! library page's own requests against a loopback server that plays Jellyfin. The library is
//! built from real widgets, so these run on the virtual display of
//! scripts/smoke-linux-toast-behaviour.sh.

mod folder_queue;
mod live;
mod resumed_queue;
mod server_subtitles;
mod skip_intro;

use super::*;
use crate::tests::{on_gtk_thread, settle_main_loop};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::Instant;

const FILM: &str = "51d0a6ed629f4ef78fbe19b4c451952b";
const OTHER: &str = "51d0a6ed629f4ef78fbe19b4c451952c";
const EPISODE: &str = "51d0a6ed629f4ef78fbe19b4c451952d";
const MOVIES: &str = "00000000000000000000000000000901";
const MUSIC: &str = "00000000000000000000000000000902";
const ALBUM: &str = "00000000000000000000000000000903";
const SONG: &str = "00000000000000000000000000000904";
const OTHER_SONG: &str = "00000000000000000000000000000914";
const THIRD_SONG: &str = "00000000000000000000000000000924";
/// An album that the server labels for adults.
const HIDDEN: &str = "00000000000000000000000000000905";
/// The answer of a server, with 401, for a folder that it closes to the account.
const NOT_PERMITTED: &[u8] = br#""Viewer is not permitted to access Library Music.""#;
const LENGTH: f64 = 120.0;
/// Where the titles of every film end.
const INTRO_END: f64 = 40.0;
const TICKS: f64 = 10_000_000.0;
const WAIT: Duration = Duration::from_secs(60);

/// `seconds` of silence: the smallest original the engine plays and seeks in for real.
fn wav(seconds: u32) -> Vec<u8> {
    let rate = 8000_u32;
    let data = rate * seconds;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&8_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.resize(out.len() + data as usize, 128);
    out
}

/// It has a cover: for one without, the player asks for a frame whenever it has time.
fn film(id: &str, name: &str) -> Value {
    let now = glib::DateTime::now_utc().unwrap();
    let now = now.format("%Y-%m-%dT%H:%M:%SZ").unwrap();
    json!({"Id":id,"Name":name,"Type":"Movie","ProductionYear":1999,"DateCreated":now.as_str(),
        "ImageTags":{"Primary":"one"},
        "RunTimeTicks":(LENGTH * TICKS) as u64,
        "UserData":{"PlaybackPositionTicks":0,"Played":false}})
}

/// Another client reported `seconds` of it to the server.
fn reported(mut item: Value, seconds: f64) -> Value {
    item["UserData"]["PlaybackPositionTicks"] = ((seconds * TICKS) as u64).into();
    item
}

/// What the server does and what it was asked.
struct Host {
    items: Mutex<Vec<Value>>,
    lines: Mutex<Vec<String>>,
    media: Vec<u8>,
    /// The one film that is another file.
    other_media: Mutex<Option<(String, Vec<u8>)>>,
    /// These subtitle files do not come yet, and those are damaged, by their numbers.
    slow_subtitles: Mutex<HashSet<String>>,
    damaged_subtitles: Mutex<HashSet<String>>,
    /// The account that signs in.
    account: AtomicU8,
    /// Every answer is an error, or that the sign-in is no longer good.
    away: AtomicBool,
    /// It does not tell its newest titles.
    no_newest: AtomicBool,
    /// It does not tell what was played last.
    no_played: AtomicBool,
    /// It does not say in which folders these titles are.
    unplaced: Mutex<HashSet<String>>,
    /// It does not search.
    no_search: AtomicBool,
    /// The film does not come: it hangs, and is refused after a while.
    hangs: AtomicBool,
    expired: AtomicBool,
    /// The answer to "how can this be played" waits.
    slow: AtomicBool,
    playback_status: AtomicUsize,
    /// A saved playlist lookup fails when it contains all of these IDs.
    refused_saved_ids: Mutex<Vec<&'static str>>,
    /// It has a library of films, which the viewer can open.
    library: AtomicBool,
    /// So many more albums are in its library of music.
    more_albums: AtomicUsize,
    /// The page of albums that starts there is answered with this status, unless it is 0.
    bad_page: AtomicUsize,
    bad_status: AtomicUsize,
    /// The account may not open these folders.
    refused: Mutex<HashSet<String>>,
    /// It does not tell its libraries.
    no_views: AtomicBool,
    /// More libraries, and what is in these folders.
    more_views: Mutex<Vec<Value>>,
    folders: Mutex<HashMap<String, Vec<Value>>>,
    /// All its folders, as it tells them in one list, and whether that list is on its way for long.
    all_folders: Mutex<Vec<Value>>,
    slow_folders: AtomicBool,
    fail_folders: AtomicBool,
    /// It has a library of music with one album and one song.
    music: AtomicBool,
    /// Those who listen for its events. None may while it is deaf.
    peers: Mutex<Vec<tungstenite::WebSocket<TcpStream>>>,
    deaf: AtomicBool,
    stop: AtomicBool,
}

impl Host {
    fn refuses(&self, query: &str) -> bool {
        let refused = self.refused.lock().unwrap();
        let mut folders = refused.iter();
        folders.any(|id| query.contains(&format!("parentId={id}")))
    }
}

struct Server {
    url: String,
    host: Arc<Host>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start(items: Vec<Value>) -> Self {
        Self::start_with(items, wav(LENGTH as u32))
    }

    /// Every film and song is `media`.
    fn start_with(items: Vec<Value>, media: Vec<u8>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let host = Arc::new(Host {
            items: Mutex::new(items),
            lines: Mutex::default(),
            media,
            other_media: Mutex::default(),
            slow_subtitles: Mutex::default(),
            damaged_subtitles: Mutex::new(HashSet::from(["2".to_owned()])),
            account: AtomicU8::new(1),
            away: AtomicBool::new(false),
            no_newest: AtomicBool::new(false),
            no_played: AtomicBool::new(false),
            no_search: AtomicBool::new(false),
            unplaced: Mutex::default(),
            hangs: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            slow: AtomicBool::new(false),
            playback_status: AtomicUsize::new(0),
            refused_saved_ids: Mutex::new(Vec::new()),
            library: AtomicBool::new(false),
            more_albums: AtomicUsize::new(0),
            bad_page: AtomicUsize::new(0),
            bad_status: AtomicUsize::new(0),
            refused: Mutex::default(),
            no_views: AtomicBool::new(false),
            more_views: Mutex::default(),
            folders: Mutex::default(),
            all_folders: Mutex::default(),
            slow_folders: AtomicBool::new(false),
            fail_folders: AtomicBool::new(false),
            music: AtomicBool::new(false),
            peers: Mutex::default(),
            deaf: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        });
        let served = Arc::clone(&host);
        let thread = std::thread::spawn(move || {
            while !served.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let host = Arc::clone(&served);
                        // A reader may hang up in the middle of an answer.
                        std::thread::spawn(move || {
                            if wants_events(&stream) {
                                if !host.deaf.load(Ordering::SeqCst) {
                                    let peer = tungstenite::accept(stream).unwrap();
                                    host.peers.lock().unwrap().push(peer);
                                }
                                return;
                            }
                            drop(answer(&stream, &host));
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        Self {
            url,
            host,
            thread: Some(thread),
        }
    }

    fn change(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut items = self.host.items.lock().unwrap();
        change(items.iter_mut().find(|item| item["Id"] == id).unwrap());
    }

    fn never_heard_of_playback(&self) {
        let lines = self.host.lines.lock().unwrap();
        assert!(!lines.is_empty());
        for line in lines.iter() {
            assert!(
                !line.contains("/Sessions/Playing") && !line.contains("/UserData"),
                "the server heard of the playback: {line}"
            );
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.host.slow.store(false, Ordering::SeqCst);
        self.host.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.take().unwrap().join();
    }
}

fn wants_events(stream: &TcpStream) -> bool {
    let question = b"GET /socket";
    let mut head = [0; 11];
    while stream
        .peek(&mut head)
        .is_ok_and(|read| (1..head.len()).contains(&read))
    {}
    head == *question
}

const FOLDER_LIST: &str = "includeItemTypes=Folder";

fn answer(mut stream: &TcpStream, host: &Host) -> std::io::Result<()> {
    stream.set_read_timeout(Some(WAIT))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let (mut length, mut range) = (0, None);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        } else if name.eq_ignore_ascii_case("range") {
            range = value
                .trim()
                .strip_prefix("bytes=")
                .and_then(|range| range.split_once('-'))
                // Without an end it is the rest.
                .map(|(from, to)| (from.parse().unwrap(), to.parse().unwrap_or(usize::MAX)));
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    host.lines.lock().unwrap().push(line.trim_end().to_owned());
    let address = line.split(' ').nth(1).unwrap_or("");
    let (route, query) = address.split_once('?').unwrap_or((address, ""));
    let bad = host.bad_status.load(Ordering::SeqCst);
    let playback_status = host.playback_status.load(Ordering::SeqCst);
    let refuses_saved = query.contains("fields=MediaSources") && query.contains("ids=") && {
        let ids = host.refused_saved_ids.lock().unwrap();
        !ids.is_empty() && ids.iter().all(|id| query.contains(id))
    };
    let (status, headers, body) = if bad != 0
        && query.contains(&format!("parentId={MUSIC}"))
        && first_row(query) == host.bad_page.load(Ordering::SeqCst)
    {
        (bad as u16, String::new(), NOT_PERMITTED.to_vec())
    } else if route.ends_with("/PlaybackInfo") && playback_status != 0 {
        (playback_status as u16, String::new(), Vec::new())
    } else if route.ends_with("/Ancestors") && bad == 302 {
        (302, String::new(), Vec::new())
    } else if route.ends_with("/Ancestors")
        && host
            .unplaced
            .lock()
            .unwrap()
            .iter()
            .any(|id| route.contains(id))
    {
        (500, String::new(), Vec::new())
    } else if route.ends_with("/Ancestors") && host.refused.lock().unwrap().contains(MOVIES) {
        (404, String::new(), Vec::new())
    } else if host.refuses(query) {
        (401, String::new(), NOT_PERMITTED.to_vec())
    } else if refuses_saved
        || host.away.load(Ordering::SeqCst)
        || host.no_newest.load(Ordering::SeqCst) && query.contains("DateCreated")
        || host.no_played.load(Ordering::SeqCst) && query.contains("DatePlayed")
        || host.no_search.load(Ordering::SeqCst) && query.contains("searchTerm=")
        || host.no_views.load(Ordering::SeqCst) && route.ends_with("/UserViews")
    {
        (503, String::new(), Vec::new())
    } else if host.expired.load(Ordering::SeqCst) && !route.contains("/AuthenticateByName") {
        (401, String::new(), Vec::new())
    } else if let Some((_, file)) = route.split_once("/Subtitles/") {
        let text = "1\n00:00:00,000 --> 00:01:40,000\nA line\n";
        let number = file.split('/').next().unwrap_or_default();
        while host.slow_subtitles.lock().unwrap().contains(number)
            && !host.stop.load(Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        let damaged = host.damaged_subtitles.lock().unwrap().contains(number);
        let text = if damaged { "<html>no</html>" } else { text };
        (200, String::new(), text.into())
    } else if route.contains("/Videos/") && host.hangs.load(Ordering::SeqCst) {
        // Longer than a server may take for a seek.
        std::thread::sleep(okp_mpv::SeekUnderWay::ANSWERS_WITHIN + Duration::from_secs(2));
        (503, String::new(), Vec::new())
    } else if route.contains("/Videos/") || route.contains("/Audio/") {
        let other = host.other_media.lock().unwrap();
        let other = other.as_ref().filter(|(id, _)| route.contains(id));
        let media = other.map_or(&host.media, |(_, media)| media);
        let (from, to): (usize, usize) = range.unwrap_or((0, media.len() - 1));
        let to = to.min(media.len() - 1);
        let headers = format!(
            "Content-Range: bytes {from}-{to}/{}\r\nETag: \"one\"\r\n",
            media.len()
        );
        (206, headers, media[from..=to].to_vec())
    } else if query.contains(FOLDER_LIST) {
        while host.slow_folders.load(Ordering::SeqCst) && !host.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        if host.fail_folders.load(Ordering::SeqCst) {
            (503, String::new(), Vec::new())
        } else {
            let rows = host.all_folders.lock().unwrap();
            let reply = json!({"TotalRecordCount":rows.len(),"Items":*rows});
            (200, String::new(), reply.to_string().into_bytes())
        }
    } else {
        while route.ends_with("/PlaybackInfo") && host.slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let reply = reply(host, route, query).to_string();
        (200, String::new(), reply.into_bytes())
    };
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Content-Type: application/json\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn first_row(query: &str) -> usize {
    let mut fields = query.split('&').filter_map(|field| field.split_once('='));
    let start = fields.find(|(name, _)| *name == "startIndex");
    start.map_or(0, |(_, value)| value.parse().unwrap())
}

fn reply(host: &Host, route: &str, query: &str) -> Value {
    if route.contains("/MediaSegments/") {
        let end = INTRO_END * TICKS;
        return json!({"Items":[{"Type":"Intro","StartTicks":0,"EndTicks":end as i64}]});
    }
    if route.ends_with("/Ancestors") {
        // Its folder has no mark before the list of all folders tells of that.
        let folders = host.all_folders.lock().unwrap();
        let items = host.items.lock().unwrap();
        let mut item = items
            .iter()
            .filter(|_| !host.slow_folders.load(Ordering::SeqCst));
        let item = item.find(|item| route.contains(item["Id"].as_str().unwrap()));
        let above = |row: &&Value| item.is_some_and(|item| row["Id"] == item["ParentId"]);
        // A library of its own, and not the one of the films.
        let views = host.more_views.lock().unwrap();
        if let Some(view) = views.iter().find(above) {
            return json!([view]);
        }
        let mut chain: Vec<_> = folders.iter().filter(above).cloned().collect();
        chain.push(json!({"Id":MOVIES,"Name":"Movies","Type":"CollectionFolder"}));
        return Value::Array(chain);
    }
    let more = host.more_views.lock().unwrap();
    if route.ends_with("/UserViews") && !more.is_empty() {
        return json!({"TotalRecordCount":more.len(),"Items":*more});
    }
    let folders = host.folders.lock().unwrap();
    let inside = folders
        .iter()
        .find(|(id, _)| query.contains(&format!("parentId={id}")));
    if let Some((_, rows)) = inside {
        let start = first_row(query);
        if let Some(ids) = query.split('&').find_map(|part| part.strip_prefix("ids=")) {
            let named = |row: &&Value| ids.contains(row["Id"].as_str().unwrap());
            let page: Vec<_> = rows.iter().filter(named).collect();
            return json!({"TotalRecordCount":page.len(),"StartIndex":0,"Items":page});
        }
        if let Some(term) = query
            .split('&')
            .find_map(|part| part.strip_prefix("searchTerm="))
        {
            let term = term.replace("%20", " ").replace('+', " ");
            let named = |row: &&Value| row["Name"].as_str().unwrap().contains(&term);
            let page: Vec<_> = rows.iter().filter(named).collect();
            return json!({"TotalRecordCount":page.len(),"StartIndex":0,"Items":page});
        }
        let page: Vec<_> = rows.iter().skip(start).take(36).collect();
        return json!({"TotalRecordCount":rows.len(),"StartIndex":start,"Items":page});
    }
    let items = host.items.lock().unwrap().clone();
    let id = |item: &Value| item["Id"].as_str().unwrap().to_owned();
    let rows: Vec<Value> = if route.ends_with("/Users/Me") {
        let user = host.account.load(Ordering::SeqCst);
        return json!({"Id":format!("00000000-0000-0000-0000-0000000000{user:02}"),"Name":"Viewer","Policy":{"EnableAllFolders":true}});
    } else if route.ends_with("/Users/AuthenticateByName") {
        let user = host.account.load(Ordering::SeqCst);
        return json!({"User":{"Id":format!("00000000-0000-0000-0000-0000000000{user:02}"),
            "Name":"Viewer"},"ServerId":"00000000-0000-0000-0000-000000000801",
            "AccessToken":"private-token"});
    } else if [SONG, OTHER_SONG, THIRD_SONG]
        .iter()
        .any(|song| route.contains(song))
    {
        return json!({"MediaSources":[{"Id":"song","Protocol":"File","SupportsDirectPlay":true,
            "Container":"wav","MediaStreams":[{"Type":"Audio"}]}]});
    } else if route.ends_with("/UserViews") && host.music.load(Ordering::SeqCst) {
        vec![json!({"Id":MUSIC,"Name":"Music","Type":"CollectionFolder",
            "CollectionType":"music","IsFolder":true})]
    } else if query.contains(&format!("parentId={MUSIC}"))
        && host.more_albums.load(Ordering::SeqCst) > 0
    {
        let (total, start) = (host.more_albums.load(Ordering::SeqCst), first_row(query));
        let album = |n| json!({"Id":format!("000000000000000000000000000a{n:04}"),"Name":format!("Album {n:04}"),"Type":"MusicAlbum","IsFolder":true});
        let rows: Vec<_> = (start..total.min(start + 36)).map(album).collect();
        return json!({"TotalRecordCount":total,"StartIndex":start,"Items":rows});
    } else if query.contains(&format!("parentId={MUSIC}")) {
        vec![
            json!({"Id":ALBUM,"Name":"An Album","Type":"MusicAlbum","IsFolder":true,
                "ImageTags":{"Primary":"one"}}),
            json!({"Id":HIDDEN,"Name":"Another Album","Type":"MusicAlbum","IsFolder":true,
                "Tags":["Adult"]}),
        ]
    } else if query.contains(&format!("parentId={ALBUM}")) {
        vec![json!({"Id":SONG,"Name":"A Song","Type":"Audio","AlbumId":ALBUM})]
    } else if route.ends_with("/PlaybackInfo") {
        let item = items.iter().find(|item| route.contains(&id(item)));
        let editions = item
            .and_then(|item| item["MediaSourceCount"].as_u64())
            .unwrap_or(1);
        let mut sources: Vec<_> = (1..=editions)
            .map(|n| {
                json!({"Id":format!("edit{n}"),"Protocol":"File","SupportsDirectPlay":true,
                    "Container":"wav","RunTimeTicks":(LENGTH * TICKS) as u64,
                    "Size":host.media.len(),
                    "MediaStreams":item.map_or(Value::Null, |item| item["MediaStreams"].clone())})
            })
            .collect();
        if item.is_some_and(|item| item["Unplayable"] == true) {
            sources.clear();
        }
        if item.is_some_and(|item| item["LastEditionFirst"] == true) {
            sources.reverse();
        }
        return json!({"MediaSources":sources});
    } else if query.contains(&format!("parentId={MOVIES}")) {
        items
    } else if route.ends_with("/UserViews") && host.library.load(Ordering::SeqCst) {
        vec![
            json!({"Id":"00000000-0000-0000-0000-000000000901","Name":"Movies","Type":"CollectionFolder",
            "CollectionType":"movies","IsFolder":true}),
        ]
    } else if route.ends_with("/UserItems/Resume") {
        let closed = host.refused.lock().unwrap().contains(MOVIES);
        let started = |item: &Value| !closed && item["UserData"]["PlaybackPositionTicks"] != 0;
        items.into_iter().filter(started).collect()
    } else if let Some(item) = items
        .iter()
        .find(|item| route.ends_with(&format!("/Items/{}", id(item))))
    {
        return item.clone();
    } else if route.ends_with("/Items") && query.contains("ids=") {
        items
            .into_iter()
            .filter(|item| query.contains(&id(item)))
            .map(|mut item| {
                item["MediaSources"] = json!([{"Id":"edit1","Protocol":"File","Container":"wav"}]);
                item
            })
            .collect()
    } else if query.contains("searchTerm=Harbour") {
        let named = |item: &Value| item["Name"].as_str().unwrap().contains("Harbour");
        items.into_iter().filter(named).collect()
    } else if route.ends_with("/Items") && query.contains("DateCreated") {
        // The list of films alone has all of them, unless their library is closed to the account.
        let films = query
            .split('&')
            .any(|part| part == "includeItemTypes=Movie");
        let closed = films && host.refused.lock().unwrap().contains(MOVIES);
        let listed = |item: &Value| {
            !closed && item["Unlisted"] != true && (films || item["AmongFilms"] != true)
        };
        items.into_iter().filter(listed).collect()
    } else {
        Vec::new()
    };
    json!({"TotalRecordCount":rows.len(),"Items":rows})
}

impl LibrarySurface {
    /// Press the card of this title, which was left at `place`.
    fn open_details(&self, mut entry: Value, id: String, place: f64) {
        if !entry["video"].is_object() {
            entry["video"] = json!({"id":id,"title":entry["title"],"kind":"Movie",
                "position":place,"duration":LENGTH});
        }
        entry["id"] = id.into();
        self.open_title(&entry, None);
    }
}

/// One start of the player with its library page signed in, and the history in `folder`.
struct Player {
    state: Rc<RefCell<PlayerState>>,
    library: Rc<LibrarySurface>,
    folder: PathBuf,
    toasts: Rc<RefCell<Vec<String>>>,
    played: Rc<Cell<usize>>,
}

impl Player {
    fn start(server: &Server, folder: &Path) -> Self {
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(folder.join("settings.json")),
            history: history::HistoryStore::open_test(folder.join("history.json")),
            ..PlayerState::default()
        }));
        let library = LibrarySurface::new(Rc::clone(&state));
        Self::with(server, folder, state, library)
    }

    fn with(
        server: &Server,
        folder: &Path,
        state: Rc<RefCell<PlayerState>>,
        library: Rc<LibrarySurface>,
    ) -> Self {
        let player = Self::signed_out(folder, state, library);
        player.sign_in(server);
        player
    }

    fn signed_out(
        folder: &Path,
        state: Rc<RefCell<PlayerState>>,
        library: Rc<LibrarySurface>,
    ) -> Self {
        state.borrow_mut().library = Rc::downgrade(&library);
        *library.viewing_directory.borrow_mut() = Some(folder.to_owned());
        let toast = Rc::new(crate::StatusToast::new());
        let toasts = Rc::new(RefCell::new(Vec::new()));
        {
            let toasts = Rc::clone(&toasts);
            toast.label.connect_label_notify(move |label| {
                toasts.borrow_mut().push(label.text().to_string());
            });
        }
        library.set_status_toast(toast);
        let played = Rc::new(Cell::new(0));
        Self {
            state,
            library,
            folder: folder.to_owned(),
            toasts,
            played,
        }
    }

    fn sign_in(&self, server: &Server) {
        self.library.server_entry.set_text(&server.url);
        self.library.user_entry.set_text("Viewer");
        self.library.password_entry.set_text("a secret");
        self.library.keep_signed_in.set_active(false);
        self.library.sign_in();
        self.settle();
        let notice = self.library.notice.text();
        assert!(self.library.is_signed_in(), "not signed in: {notice}");
    }

    /// The seek that was just asked for waits for so long that its server must have gone.
    fn waits_in_vain(&self, look: impl Fn()) {
        let since = Instant::now();
        self.until("the server should have answered", || {
            look();
            since.elapsed() > okp_mpv::SeekUnderWay::ANSWERS_WITHIN
        });
    }

    /// Run the main loop until `done`.
    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        let context = glib::MainContext::default();
        while !done() {
            if Instant::now() >= deadline {
                let state = self.state.borrow();
                let engine = state.mpv.as_ref().map(|mpv| {
                    let place = (mpv.observed_engine_position(), mpv.last_place());
                    (
                        place,
                        mpv.observed_end().is_some(),
                        mpv.observed_playback_state(),
                        mpv.observed_playback_diagnostics(),
                        subtitles_of(self),
                    )
                });
                let failure = state.last_load_diagnostic.as_ref();
                panic!(
                    "never happened: {what}; {engine:?}, {failure:?}, {:?}",
                    state.round
                );
            }
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// Everything asked of the server is answered.
    fn settle(&self) {
        self.until("the requests are answered", || self.library.queue.is_idle());
        settle_main_loop(1);
    }

    fn open(&self, id: &str) -> String {
        self.library.play_home_movie(id.to_owned(), 0.0);
        self.settle();
        self.stream()
    }

    /// Open the page of `id` and press the button there that ends in `label`.
    fn press_on_page(&self, id: &str, label: &str) {
        let home = self.on_home();
        let place = home.iter().find(|(film, _)| film == id);
        let place = place.map_or(0.0, |(_, at)| *at as f64);
        let entry = json!({"id":id,"title":"A film"});
        self.library.open_details(entry, id.to_owned(), place);
        self.settle();
        let page = self.library.details_box.upcast_ref();
        let button = crate::tests::descendants_with_class(page, "okp-library-secondary-btn")
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().is_some_and(|text| text.ends_with(label)));
        button.expect(label).emit_clicked();
        self.settle();
    }

    fn stream(&self) -> String {
        let url = self.state.borrow().current_url.clone();
        url.expect("a film of the library is open")
    }

    /// One engine poll with the playhead at `position`.
    fn poll_at(&self, position: f64) {
        let open = self.state.borrow().current_url.clone();
        let private = self.state.borrow().private_session;
        let playhead = Playhead::new(Some(position), Some(LENGTH), true);
        self.library
            .follow_playback(open.as_deref(), playhead, private);
        self.settle();
    }

    /// Watch `id` up to `position`, then open something else.
    fn leave_at(&self, id: &str, position: f64) {
        self.open(id);
        self.poll_at(position);
        self.open_local("other.mkv");
        self.poll();
    }

    /// One engine poll as the window runs it.
    fn poll(&self) {
        crate::playlist_ops::refresh_history(&self.state);
        self.settle();
    }

    fn open_local(&self, name: &str) -> PathBuf {
        let path = self.folder.join(name);
        fs::write(&path, b"media").unwrap();
        crate::playlist_ops::load_media_path(&self.state, path.clone());
        path
    }

    fn play_song(&self, name: &str) -> PathBuf {
        let path = self.folder.join(name);
        fs::write(&path, wav(LENGTH as u32)).unwrap();
        assert!(crate::music_lane::start_lane(
            &self.state,
            MediaLane::Music,
            vec![PlaylistItem::Local(path.clone())],
            0,
            0.0
        ));
        path
    }

    /// What the return pill does.
    fn return_to_film(&self) {
        let _ = crate::music_lane::swap_lanes(&self.state);
    }

    fn lanes(&self) -> (MediaLane, Option<MediaLane>) {
        let state = self.state.borrow();
        (state.lanes.active(), state.lanes.parked_lane())
    }

    fn plays(&self, path: &Path) -> bool {
        self.state.borrow().current_file.as_deref() == Some(path)
    }

    /// What Home and the overview page say can be continued, with the places in whole seconds.
    fn on_home(&self) -> Vec<(String, u64)> {
        let model = self.library.model.borrow();
        let place = |at: Option<f64>| at.filter(|at| *at > 0.0);
        model
            .home_movies
            .iter()
            .filter_map(|movie| Some((movie.id.clone(), place(movie.position)? as u64)))
            .collect()
    }

    fn on_overview(&self) -> Vec<(String, u64)> {
        let model = self.library.model.borrow();
        let place = |at: Option<f64>| at.filter(|at| *at > 0.0);
        model
            .overview
            .iter()
            .filter_map(|row| {
                Some((
                    row["id"].as_str()?.to_owned(),
                    place(row["video"]["position"].as_f64())? as u64,
                ))
            })
            .collect()
    }

    fn continues(&self, expected: &[(&str, u64)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(id, at)| ((*id).to_owned(), *at))
            .collect();
        // The overview leads with the latest one.
        assert_eq!(
            self.on_overview(),
            expected[..expected.len().min(1)],
            "the overview page"
        );
        assert_eq!(self.on_home(), expected, "Home");
    }

    /// How often a toast said `message`. A toast shortens a long one in the middle.
    fn told(&self, message: &str) -> usize {
        let start: String = message.chars().take(20).collect();
        let toasts = self.toasts.borrow();
        toasts
            .iter()
            .filter(|toast| toast.starts_with(&start))
            .count()
    }
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_opens_with_an_empty_filter_and_back_brings_the_text_back() {
    const OTHER_LIBRARY: &str = "00000000000000000000000000000907";
    const SHOW: &str = "000000000000000000000000000d0001";
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea")]);
        let folder_row = |id: &str, name: &str, kind: &str| json!({"Id":id,"Name":name,"Type":kind,"IsFolder":true});
        let library_row = |id: &str, name: &str| {
            let mut row = folder_row(id, name, "CollectionFolder");
            row["CollectionType"] = "movies".into();
            row
        };
        *server.host.more_views.lock().unwrap() = vec![
            library_row(MOVIES, "Shows"),
            library_row(OTHER_LIBRARY, "Others"),
        ];
        let shows = vec![
            folder_row(SHOW, "Banshee", "Series"),
            folder_row("000000000000000000000000000d0002", "Other show", "Series"),
        ];
        let seasons = vec![folder_row(
            "000000000000000000000000000d0003",
            "Season 1",
            "Season",
        )];
        *server.host.folders.lock().unwrap() = HashMap::from([
            (MOVIES.to_owned(), shows.clone()),
            (SHOW.to_owned(), seasons),
            (OTHER_LIBRARY.to_owned(), shows),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let library = &player.library;
        let type_in = |text: &str| {
            library.toolbar.filter.set_text(text);
            let filter = &library.toolbar.filter;
            filter.emit_by_name::<()>("search-changed", &[]);
        };
        // Longer than GTK and the search wait after the last letter.
        let rest = || {
            let since = Instant::now();
            player.until("a pause", || since.elapsed() > SEARCH_PAUSE * 2);
            player.settle();
        };
        let cards = || {
            let mut cards = 0;
            while library.grid.child_at_index(cards).is_some() {
                cards += 1;
            }
            cards
        };
        let text = || {
            let shown = library.toolbar.filter.text().to_string();
            assert_eq!(library.model.borrow().filter, shown, "what is applied");
            shown
        };
        let searches = |term: &str, parent: &str| {
            let lines = server.host.lines.lock().unwrap();
            let (term, parent) = (format!("searchTerm={term}"), format!("parentId={parent}"));
            let asked = lines.iter();
            asked
                .filter(|line| line.contains(&term) && line.contains(&parent))
                .count()
        };

        for narrow in [false, true] {
            library.set_narrow(narrow);
            library.open_root(MOVIES);
            player.settle();
            assert_eq!((text().as_str(), cards()), ("", 2));
            type_in("Banshee");
            rest();
            assert_eq!(cards(), 1);
            let before = searches("Banshee", MOVIES);
            let show = library.model.borrow().path[0].entries[0].clone();
            library.open_folder(&show);
            rest();
            assert_eq!((text().as_str(), cards()), ("", 1), "the season is listed");
            assert!(!library.status.is_visible(), "{}", library.status.text());
            assert_eq!(searches("", SHOW), 0, "nothing to look for in the show");
            assert!(!library.toolbar.filter_toggle.is_active());

            type_in("Season");
            library.back();
            assert_eq!((text().as_str(), cards()), ("Banshee", 1));
            assert_eq!(library.toolbar.filter_toggle.is_active(), narrow);
            rest();
            assert_eq!((text().as_str(), cards()), ("Banshee", 1));
            assert_eq!(searches("Banshee", MOVIES), before + 1);

            for elsewhere in [OTHER_LIBRARY, "", COMPUTER_ID] {
                library.open_root(MOVIES);
                player.settle();
                type_in("Banshee");
                library.open_root(elsewhere);
                rest();
                assert_eq!(text(), "", "in {elsewhere:?}");
            }
        }

        library.open_root("");
        type_in("Banshee");
        library.leave_account(false);
        player.settle();
        assert_eq!(text(), "", "after signing out");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn only_the_text_that_stays_in_the_filter_is_searched_for() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea")]);
        server.host.library.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        player.library.open_root(MOVIES);
        player.settle();
        let searched = || -> Vec<String> {
            let lines = server.host.lines.lock().unwrap();
            let terms = lines.iter().filter_map(|line| {
                let (_, rest) = line.split_once("searchTerm=")?;
                Some(rest.split(['&', ' ']).next()?.to_owned())
            });
            terms.collect()
        };
        let type_in = |text: &str| {
            let filter = &player.library.toolbar.filter;
            filter.set_text(text);
            filter.emit_by_name::<()>("search-changed", &[]);
        };
        let answered = || {
            let model = player.library.model.borrow();
            model.found.as_ref().is_some_and(|found| !found.searching)
        };
        for text in ["ni", "nig", "night"] {
            type_in(text);
        }
        player.until("the last text is searched for", answered);
        assert_eq!(searched(), ["night"]);

        // Something else holds the queue, and the viewer types on slowly meanwhile.
        server.host.slow.store(true, Ordering::SeqCst);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        for text in ["se", "sea"] {
            type_in(text);
            let typed = Instant::now();
            player.until("a pause", || typed.elapsed() > SEARCH_PAUSE * 2);
        }
        server.host.slow.store(false, Ordering::SeqCst);
        player.until("the last text is searched for", answered);
        assert_eq!(searched(), ["night", "sea"]);

        // A search that failed is told beside the row that matches, and Enter repeats it.
        let status = &player.library.status;
        server.host.away.store(true, Ordering::SeqCst);
        type_in("at");
        player.until("the search fails", answered);
        assert!(status.is_visible(), "nothing says that the search failed");
        let failed = searched().len();
        server.host.away.store(false, Ordering::SeqCst);
        player
            .library
            .toolbar
            .filter
            .emit_by_name::<()>("activate", &[]);
        player.until("the text is searched for again", answered);
        assert_eq!(searched().len(), failed + 1);
        assert!(!status.is_visible(), "{}", status.text());

        // Other folders are hidden, and the search for it fails: what was found can be in one.
        let found = || {
            let model = player.library.model.borrow();
            let found = model.found.as_ref().unwrap();
            (found.rows.len(), found.error.is_some())
        };
        assert_eq!(found(), (1, false));
        server.host.away.store(true, Ordering::SeqCst);
        player.library.search_again();
        player.until("the repeated search fails", || found().1);
        assert_eq!(found().0, 0);
        assert!(status.is_visible(), "nothing says that the search failed");
        server.host.away.store(false, Ordering::SeqCst);
        let failed = searched().len() - 1;

        // "This computer" has nothing to search in, nor a grid.
        type_in("night");
        player.library.open_root(COMPUTER_ID);
        let left = Instant::now();
        player.until("a pause", || left.elapsed() > SEARCH_PAUSE * 2);
        player.settle();
        assert_eq!(searched().len(), failed + 1);
        let toolbar = &player.library.toolbar;
        assert!(!toolbar.view_tabs.is_visible() && !toolbar.view_toggle.is_visible());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_subtitles_beside_a_film_are_in_the_menu_and_the_chosen_one_stays() {
    on_gtk_thread(|| {
        let subtitle = |index: i32, language: &str| {
            json!({"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
                "Codec":"subrip","Index":index,"Language":language})
        };
        let mut sea = film(FILM, "A Night at Sea");
        sea["MediaStreams"] = json!([
            subtitle(0, "heb"),
            subtitle(1, "rus"),
            subtitle(2, "ukr"), // damaged on the server
            subtitle(3, "eng"),
        ]);
        let server = Server::start(vec![sea]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        player.state.borrow_mut().mpv = Some(mpv);
        // The name of each subtitle in the menu, and which one is on.
        let menu = || -> Vec<(String, bool)> {
            let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
            let subtitles = tracks.filter(|track| track.kind == TrackKind::Subtitle);
            subtitles
                .map(|track| (crate::track_popovers::track_label(&track), track.selected))
                .collect()
        };
        let playing = || {
            let state = player.state.borrow();
            let playback = state.mpv.as_ref().unwrap().observed_playback_state();
            playback.time_pos.is_some_and(|at| at > 0.0)
        };
        // What the window does when the engine tells that the film has loaded.
        let has_loaded = || {
            player.until("the film plays", playing);
            player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            crate::playlist_ops::history_media_loaded(&player.state);
        };
        let shows = |expected: &[(&str, bool)]| {
            let expected: Vec<_> = expected
                .iter()
                .map(|(name, on)| ((*name).to_owned(), *on))
                .collect();
            player.until(&format!("the menu has {expected:?}"), || {
                crate::playlist_ops::refresh_history(&player.state);
                menu() == expected
            });
        };
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            lines
                .iter()
                .filter(|line| line.contains("/Subtitles/"))
                .count()
        };

        player.open(FILM);
        has_loaded();
        let (hebrew, russian, english) = ("עברית", "Русский", "English");
        shows(&[(hebrew, false), (russian, false), (english, false)]);
        assert_eq!(asked(), 4);
        let id = {
            let tracks = crate::track_popovers::read_tracks(&player.state);
            let track = tracks.iter().find(|it| it.lang.as_deref() == Some("rus"));
            track.unwrap().id
        };
        let slot = okp_core::hand_picked_tracks::TrackSlot::Subtitle;
        assert!(crate::file_choices::pick_track(
            &player.state,
            slot,
            Some(id)
        ));
        shows(&[(hebrew, false), (russian, true), (english, false)]);

        // The film loads again, and the server has one file less: the engine counts anew.
        server.change(FILM, |item| {
            item["MediaStreams"].as_array_mut().unwrap().remove(0);
        });
        player.play_song("song.wav");
        has_loaded();
        shows(&[]);
        player.return_to_film();
        player.settle();
        has_loaded();
        shows(&[(russian, true), (english, false)]);

        // Turned off, it stays off.
        assert!(crate::file_choices::pick_track(&player.state, slot, None));
        shows(&[(russian, false), (english, false)]);
        player.play_song("song.wav");
        has_loaded();
        player.return_to_film();
        player.settle();
        has_loaded();
        shows(&[(russian, false), (english, false)]);

        // A short private session stops them on their way. They come when it is over.
        player.play_song("song.wav");
        has_loaded();
        player.return_to_film();
        player.settle();
        has_loaded();
        crate::playback::switch_private_session(&player.state);
        shows(&[]);
        assert!(!player.state.borrow().server_subtitles.is_busy());
        crate::playback::switch_private_session(&player.state);
        shows(&[(russian, false), (english, false)]);

        // Nothing is asked for in a private session.
        let before = asked();
        crate::playback::switch_private_session(&player.state);
        player.open(FILM);
        has_loaded();
        let since = Instant::now();
        player.until("a while", || {
            crate::playlist_ops::refresh_history(&player.state);
            since.elapsed() > Duration::from_secs(1)
        });
        assert_eq!((asked(), menu()), (before, Vec::new()));
        server.never_heard_of_playback();

        // Closing the player leaves none of the files.
        crate::playback::switch_private_session(&player.state);
        player.open(FILM);
        has_loaded();
        shows(&[(russian, false), (english, false)]);
        let files: Vec<_> = crate::track_popovers::read_tracks(&player.state)
            .into_iter()
            .filter_map(|track| track.external_filename)
            .collect();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|file| Path::new(file).exists()));
        let app = crate::tests::test_application();
        let window = gtk::ApplicationWindow::builder().application(&app).build();
        window.present();
        let state = Rc::clone(&player.state);
        crate::keyboard::connect_progress_persistence(&app, &window, state, Rc::default());
        window.close();
        assert!(!files.iter().any(|file| Path::new(file).exists()));
        settle_main_loop(20); // the shutdown ends
    });
}

/// The subtitles of the open film: their languages, and the one that is on.
fn subtitles_of(player: &Player) -> (Vec<String>, Option<String>) {
    let tracks = crate::track_popovers::read_tracks(&player.state).into_iter();
    let tracks = tracks.filter(|track| track.kind == TrackKind::Subtitle);
    let tracks: Vec<_> = tracks
        .map(|track| (track.lang.unwrap_or_default(), track.selected))
        .collect();
    let on = tracks.iter().find(|(_, selected)| *selected);
    let on = on.map(|(language, _)| language.clone());
    (
        tracks.into_iter().map(|(language, _)| language).collect(),
        on,
    )
}

/// A player of its own over libmpv, with the choices that are on the disk in `folder`.
fn start_player(server: &Server, folder: &Path) -> Player {
    use okp_core::jellyfin::{SubtitleChoices, SubtitleMemory};
    let player = Player::start(server, folder);
    let silent = [("ao".to_owned(), "null".to_owned())];
    let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
    let per_file = okp_core::hand_picked_tracks::PER_FILE_OPTIONS;
    mpv.reset_with_each_file(per_file).unwrap();
    mpv.start_event_pump();
    mpv.wait_for_answers(Duration::from_secs(20)); // the machine of the tests can be busy
    let choices = SubtitleChoices::at(folder.join("jellyfin-subtitles.json"));
    let mut state = player.state.borrow_mut();
    state.server_film.memory = SubtitleMemory::new(choices);
    state.mpv = Some(mpv);
    drop(state);
    player
}

/// What the window does when the engine tells that the film has loaded.
fn film_has_loaded(player: &Player) {
    // The clock alone can still be that of the film before.
    player.until("the film loads", || {
        let events = {
            let state = &mut *player.state.borrow_mut();
            let mpv = state.mpv.as_ref().unwrap();
            let resolver = &mut state.url_resolver;
            state.resolved_playback.take_entry_events(mpv, resolver)
        };
        events.into_iter().any(|event| {
            let entry = event.playlist_entry_id;
            if crate::playlist_ops::is_stale_engine_entry(&player.state, entry) {
                return false;
            }
            if let okp_mpv::MpvEvent::EndFile {
                reason: okp_mpv::EndFileReason::Error(error),
                diagnostic_messages,
                ..
            } = &event.event
            {
                panic!("the film did not open: {error:?}, {diagnostic_messages:?}");
            }
            matches!(event.event, okp_mpv::MpvEvent::FileLoaded { .. })
        })
    });
    player.until("the film plays", || {
        let state = player.state.borrow();
        let playback = state.mpv.as_ref().unwrap().observed_playback_state();
        playback.time_pos.is_some_and(|at| at > 0.0)
    });
    player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    // The engine can tell of it twice.
    crate::playlist_ops::history_media_loaded(&player.state);
    crate::playlist_ops::history_media_loaded(&player.state);
    crate::playlist_ops::try_pending_playback_preferences(&player.state);
}

/// Open `films[0]` on its page. The others of its folder come into Up Next.
fn open_on_page(player: &Player, films: &[&str]) {
    let film = ChosenVideo {
        id: films[0].to_owned(),
        version: None,
        folder: films.iter().map(|&film| film.to_owned()).collect(),
        picked: None,
    };
    player
        .library
        .open_choice(film, VideoStart::Resume(0.0), None);
    player.settle();
}

fn go_to_next_row(player: &Player) {
    let before = player.stream();
    assert!(crate::playlist_ops::advance_playlist_on_eof(&player.state));
    player.settle();
    player.until("the next row opens", || player.stream() != before);
}

fn subtitle_on(player: &Player) -> Option<i64> {
    let tracks = crate::track_popovers::read_tracks(&player.state);
    let mut on = tracks
        .iter()
        .filter(|it| it.kind == TrackKind::Subtitle && it.selected);
    on.next().map(|track| track.id)
}

/// After some polls `done` holds, also a moment later.
fn after_polls(player: &Player, what: &str, done: impl Fn() -> bool) {
    player.until(what, || {
        crate::playlist_ops::refresh_history(&player.state);
        done()
    });
    let since = Instant::now();
    player.until("a moment", || {
        crate::playlist_ops::refresh_history(&player.state);
        since.elapsed() > Duration::from_millis(300)
    });
    assert!(done(), "{what}, and then no more");
}

/// Sound and two subtitle tracks of one language: a forced one, and the full text.
fn matroska(seconds: u32, language: &str) -> Vec<u8> {
    fn element(id: &[u8], body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let size = (1u64 << 56) | body.len() as u64;
        [id, &size.to_be_bytes(), body].concat()
    }
    let track = |number: u8, kind: u8, codec: &str, more: Vec<u8>| {
        let parts = [
            element(&[0xD7], [number]),
            element(&[0x73, 0xC5], [number]),
            element(&[0x83], [kind]),
            element(&[0x86], codec),
            element(&[0x88], [0]),
            more,
        ];
        element(&[0xAE], parts.concat())
    };
    let text = |name: &str, forced: u8| {
        let parts = [
            element(&[0x22, 0xB5, 0x9C], language),
            element(&[0x53, 0x6E], name),
            element(&[0x55, 0xAA], [forced]),
        ];
        parts.concat()
    };
    let sound = [
        element(&[0xB5], 8000f64.to_be_bytes()),
        element(&[0x9F], [1]),
        element(&[0x62, 0x64], [16]),
    ];
    let tracks = [
        track(1, 2, "A_PCM/INT/LIT", element(&[0xE1], sound.concat())),
        track(2, 17, "S_TEXT/UTF8", text("Forced", 1)),
        track(3, 17, "S_TEXT/UTF8", text("Full", 0)),
    ];
    let info = [
        element(&[0x2A, 0xD7, 0xB1], [0x0F, 0x42, 0x40]),
        element(&[0x44, 0x89], (f64::from(seconds) * 1000.0).to_be_bytes()),
        element(&[0x4D, 0x80], "test"),
        element(&[0x57, 0x41], "test"),
    ];
    let mut segment = element(&[0x15, 0x49, 0xA9, 0x66], info.concat());
    segment.extend(element(&[0x16, 0x54, 0xAE, 0x6B], tracks.concat()));
    for second in 0..seconds {
        let mut cluster = element(&[0xE7], (second * 1000).to_be_bytes());
        let mut block = vec![0x81, 0, 0, 0x80];
        block.resize(4 + 16_000, 0);
        cluster.extend(element(&[0xA3], block));
        for track in [0x82, 0x83].into_iter().filter(|_| second == 0) {
            let block = [&[track, 0, 0, 0][..], b"A line"].concat();
            let group = [
                element(&[0xA1], block),
                element(&[0x9B], 50_000u32.to_be_bytes()),
            ];
            cluster.extend(element(&[0xA0], group.concat()));
        }
        segment.extend(element(&[0x1F, 0x43, 0xB6, 0x75], cluster));
    }
    let head = [
        element(&[0x42, 0x82], "matroska"),
        element(&[0x42, 0x87], [4]),
        element(&[0x42, 0x85], [2]),
    ];
    let mut file = element(&[0x1A, 0x45, 0xDF, 0xA3], head.concat());
    file.extend(element(&[0x18, 0x53, 0x80, 0x67], segment));
    file
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_track_inside_the_film_that_is_remembered_is_that_of_the_next_row_too() {
    use okp_core::hand_picked_tracks::TrackSlot;
    on_gtk_thread(|| {
        for language in ["rus", "und"] {
            let films = vec![film(FILM, "One"), film(OTHER, "Two")];
            let server = Server::start_with(films, matroska(LENGTH as u32, language));
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            player.open(FILM);
            film_has_loaded(&player);
            let full = Some(2);
            let is_full = |player: &Player| subtitle_on(player) == full;
            let pick = crate::file_choices::pick_track(&player.state, TrackSlot::Subtitle, full);
            assert!(pick);
            after_polls(&player, "the full text is on", || is_full(&player));
            drop(player);

            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM, OTHER]);
            film_has_loaded(&player);
            after_polls(&player, "it is remembered", || is_full(&player));
            go_to_next_row(&player);
            film_has_loaded(&player);
            let what = format!("the next row has the same track, {language}");
            after_polls(&player, &what, || is_full(&player));
        }
    });
}

/// The next film, a private session and the end of the player come before the next poll.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_subtitle_chosen_right_before_the_film_goes_is_kept() {
    use okp_core::hand_picked_tracks::TrackSlot;
    on_gtk_thread(|| {
        let films = [FILM, OTHER, EPISODE].map(|id| {
            let mut film = film(id, id);
            film["MediaStreams"] = json!([(0, "heb"), (1, "rus")].map(|(index, language)| {
                json!({"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
                    "Codec":"subrip","Index":index,"Language":language})
            }));
            film
        });
        let server = Server::start(films.to_vec());
        let folder = tempfile::tempdir().unwrap();
        let shows = |player: &Player, expected: Option<&str>| {
            let expected = expected.map(str::to_owned);
            let both = vec!["heb".to_owned(), "rus".to_owned()];
            let expected = (both, expected);
            let what = format!("it has {expected:?}");
            after_polls(player, &what, || subtitles_of(player) == expected);
        };
        let pick = |player: &Player, language: Option<&str>| {
            let tracks = crate::track_popovers::read_tracks(&player.state);
            let id = language.map(|language| {
                let mut tracks = tracks.iter();
                let track = tracks.find(|it| it.lang.as_deref() == Some(language));
                track.unwrap().id
            });
            let slot = TrackSlot::Subtitle;
            assert!(crate::file_choices::pick_track(&player.state, slot, id));
        };
        let kept = || {
            let text = fs::read(folder.path().join("jellyfin-subtitles.json")).unwrap();
            let films: Value = serde_json::from_slice(&text).unwrap();
            let films = films.as_object().unwrap().values();
            films
                .map(|it| (it["pick"].clone(), it["delay"].as_f64().unwrap()))
                .collect::<Vec<_>>()
        };
        let has_delay = |player: &Player, delay: f64| {
            player.until("the delay is back", || {
                let state = player.state.borrow();
                state.mpv.as_ref().unwrap().observed_subtitle_delay() == delay
            });
        };
        let russian = json!({"sidecar":{"index":1,"language":"rus"}});
        let off = json!({"off":{}});

        let player = start_player(&server, folder.path());
        open_on_page(&player, &[FILM, OTHER, EPISODE]);
        film_has_loaded(&player);
        shows(&player, None);
        pick(&player, Some("rus"));
        crate::playback::adjust_subtitle_delay(&player.state, -0.5);
        go_to_next_row(&player);
        assert_eq!(kept(), [(russian.clone(), -0.5)]);
        film_has_loaded(&player);
        shows(&player, Some("rus"));
        // A private session begins right after the choice, which was made before it.
        pick(&player, None);
        crate::playback::adjust_subtitle_delay(&player.state, 1.0);
        crate::playback::switch_private_session(&player.state);
        crate::playlist_ops::refresh_history(&player.state);
        assert!(kept().contains(&(off.clone(), 1.0)), "{:?}", kept());
        crate::playback::switch_private_session(&player.state);

        // The viewer opens another film by hand, and goes on before that one has loaded.
        let languages = Some("he,heb");
        let state = &player.state;
        state
            .borrow_mut()
            .settings
            .set_subtitle_default_language(languages);
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        shows(&player, Some("rus"));
        pick(&player, None);
        // Off is the last choice now. This is about what is kept, so Settings count again.
        state
            .borrow_mut()
            .settings
            .set_subtitle_default_language(languages);
        open_on_page(&player, &[OTHER, EPISODE]);
        go_to_next_row(&player);
        film_has_loaded(&player);
        shows(&player, Some("heb"));

        // The last film of the queue ends, and the window stays.
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        shows(&player, None);
        has_delay(&player, 0.0);
        pick(&player, Some("heb"));
        crate::playback::adjust_subtitle_delay(&player.state, 0.25);
        crate::playlist_ops::advance_playlist_on_eof(&player.state);
        assert!(player.state.borrow().current_url.is_none());
        let hebrew = json!({"sidecar":{"index":0,"language":"heb"}});
        assert!(kept().contains(&(hebrew, 0.25)), "{:?}", kept());

        // The window closes.
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        shows(&player, Some("heb"));
        has_delay(&player, 0.25);
        let app = crate::tests::test_application();
        let window = gtk::ApplicationWindow::builder().application(&app).build();
        window.present();
        let state = Rc::clone(&player.state);
        crate::keyboard::connect_progress_persistence(&app, &window, state, Rc::default());
        pick(&player, Some("rus"));
        has_delay(&player, -0.5); // its own, from the first time
        crate::playback::adjust_subtitle_delay(&player.state, 0.25);
        window.close();
        let kept = kept();
        assert_eq!(kept.len(), 2);
        assert!(kept.contains(&(russian, -0.25)), "{kept:?}");
        settle_main_loop(20); // the shutdown ends
    });
}

/// The files of a server come after the film, so there is nothing to turn off as a row loads.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn subtitles_turned_off_stay_off_along_the_queue_but_not_for_a_film_with_its_own() {
    use okp_core::hand_picked_tracks::TrackSlot;
    on_gtk_thread(|| {
        let films = [FILM, OTHER, EPISODE].map(|id| {
            let mut film = film(id, id);
            film["MediaStreams"] = json!([(0, "heb"), (1, "rus")].map(|(index, language)| {
                json!({"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
                    "Codec":"subrip","Index":index,"Language":language})
            }));
            film
        });
        let server = Server::start(films.to_vec());
        // The others have no such tracks, so what was picked in this one is not theirs. Off is.
        let with_its_own = matroska(LENGTH as u32, "eng");
        *server.host.other_media.lock().unwrap() = Some((FILM.to_owned(), with_its_own));
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        let state = &player.state;
        // That ends the last choice too: this is about the queue and what a film has of its own.
        let only_settings_count = || {
            let settings = &mut state.borrow_mut().settings;
            settings.set_subtitle_default_language(Some("ru,rus"));
        };
        only_settings_count();
        let shows = |expected: Option<&str>, what: &str| {
            film_has_loaded(&player);
            let both = ["heb".to_owned(), "rus".to_owned()];
            after_polls(&player, what, || {
                let (all, on) = subtitles_of(&player);
                all.ends_with(&both) && on.as_deref() == expected
            });
        };
        let pick = |language: Option<&str>| {
            let tracks = crate::track_popovers::read_tracks(state);
            let id = language.map(|language| {
                let mut tracks = tracks.iter();
                let track = tracks.find(|it| it.lang.as_deref() == Some(language));
                track.unwrap().id
            });
            let slot = TrackSlot::Subtitle;
            assert!(crate::file_choices::pick_track(state, slot, id));
        };
        open_on_page(&player, &[OTHER]);
        shows(Some("rus"), "the language of Settings");
        pick(Some("heb"));

        only_settings_count();
        open_on_page(&player, &[FILM, OTHER, EPISODE]);
        shows(Some("rus"), "the language of Settings");
        pick(None);
        go_to_next_row(&player);
        shows(Some("heb"), "it is remembered for this one");
        go_to_next_row(&player);
        shows(None, "Off is still what the viewer wants of the others");

        // Off of a private session goes no further than the queue of that session.
        only_settings_count();
        open_on_page(&player, &[EPISODE, OTHER, FILM]);
        shows(Some("rus"), "the language of Settings");
        crate::playback::switch_private_session(state);
        pick(None);
        crate::playback::switch_private_session(state);
        go_to_next_row(&player);
        shows(None, "its queue stays private");
        open_on_page(&player, &[EPISODE]);
        shows(Some("rus"), "the language of Settings again");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_subtitles_chosen_for_a_film_come_back_and_go_on_to_the_next_row() {
    use okp_core::hand_picked_tracks::TrackSlot;
    on_gtk_thread(|| {
        let films = [FILM, OTHER, EPISODE].map(|id| {
            let mut film = film(id, id);
            let subtitle = |index: i32, language: &str| {
                json!({"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
                    "Codec":"subrip","Index":index,"Language":language})
            };
            film["MediaStreams"] = json!([subtitle(0, "heb"), subtitle(1, "rus")]);
            film
        });
        let server = Server::start(films.to_vec());
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let started = || start_player(&server, folder.path());
        let has_loaded = |player: &Player| film_has_loaded(player);
        // Both files are there, and nothing changes any more.
        let on = |player: &Player, expected: Option<&str>| {
            let expected = (
                vec!["heb".to_owned(), "rus".to_owned()],
                expected.map(str::to_owned),
            );
            player.until(&format!("it has {expected:?}"), || {
                crate::playlist_ops::refresh_history(&player.state);
                subtitles_of(player) == expected
            });
            let since = Instant::now();
            player.until("a moment", || {
                crate::playlist_ops::refresh_history(&player.state);
                since.elapsed() > Duration::from_millis(300)
            });
            assert_eq!(subtitles_of(player), expected);
        };
        let opens = |player: &Player, id: &str, expected: Option<&str>| {
            player.open(id);
            has_loaded(player);
            on(player, expected);
        };
        let pick = |player: &Player, language: Option<&str>| {
            let tracks = crate::track_popovers::read_tracks(&player.state);
            let track = |language| {
                tracks
                    .iter()
                    .find(|it| it.lang.as_deref() == Some(language))
            };
            let id = language.map(|it| track(it).unwrap().id);
            let state = &player.state;
            assert!(crate::file_choices::pick_track(
                state,
                TrackSlot::Subtitle,
                id
            ));
            on(player, language);
        };
        let delay = |player: &Player| {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().observed_subtitle_delay()
        };

        let player = started();
        opens(&player, FILM, None);
        assert!(!file.exists(), "nobody chose anything");
        pick(&player, Some("rus"));
        crate::playback::adjust_subtitle_delay(&player.state, -0.5);
        player.until("it is moved", || delay(&player) == -0.5);
        on(&player, Some("rus"));
        // Another film has the language that was chosen last, and nothing else of it.
        opens(&player, OTHER, Some("rus"));
        assert_eq!(delay(&player), 0.0);
        opens(&player, FILM, Some("rus"));
        player.until("the delay is back", || delay(&player) == -0.5);

        // Off is this film's too when another language of Settings has ended the last choice.
        pick(&player, None);
        let state = &player.state;
        state
            .borrow_mut()
            .settings
            .set_subtitle_default_language(Some("he,heb"));
        opens(&player, OTHER, Some("heb"));
        opens(&player, FILM, None);

        // After a restart too. The next row of the queue takes over Off, and never the delay.
        drop(player);
        let player = started();
        opens(&player, FILM, None);
        // Opened on its page, it brings the rest of its folder into Up Next.
        let film = ChosenVideo {
            id: FILM.to_owned(),
            version: None,
            folder: vec![FILM.to_owned(), OTHER.to_owned(), EPISODE.to_owned()],
            picked: None,
        };
        let start = VideoStart::Resume(0.0);
        player.library.open_choice(film, start, None);
        player.settle();
        has_loaded(&player);
        on(&player, None);
        let next_row = |expected: Option<&str>| {
            let before = player.stream();
            assert!(crate::playlist_ops::advance_playlist_on_eof(&player.state));
            player.settle();
            player.until("the next row opens", || player.stream() != before);
            has_loaded(&player);
            on(&player, expected);
            assert_eq!(delay(&player), 0.0);
        };
        let languages = Some("he,heb");
        let state = &player.state;
        state
            .borrow_mut()
            .settings
            .set_subtitle_default_language(languages);
        next_row(None);
        // A language goes on as well, before that of Settings.
        pick(&player, Some("rus"));
        next_row(Some("rus"));
        // Also when it loads once more.
        player.play_song("song.wav");
        has_loaded(&player);
        player.return_to_film();
        player.settle();
        has_loaded(&player);
        on(&player, Some("rus"));
        pick(&player, Some("heb"));

        // Nothing of a private session is written down.
        let before = fs::read(&file).unwrap();
        crate::playback::switch_private_session(&player.state);
        pick(&player, Some("rus"));
        crate::playback::switch_private_session(&player.state);
        on(&player, Some("rus"));
        assert_eq!(fs::read(&file).unwrap(), before);
        opens(&player, EPISODE, Some("heb"));

        // They go with the history.
        crate::playback::clear_history_state(&mut player.state.borrow_mut()).unwrap();
        assert!(!file.exists());
        opens(&player, FILM, Some("heb")); // that of Settings, and Off is forgotten
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_film_comes_back_after_music_where_it_was_and_is_followed_again() {
    on_gtk_thread(|| {
        let server = Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0)]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        player.state.borrow_mut().mpv = Some(mpv);
        let playback = || {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().observed_playback_state()
        };
        let position = || playback().time_pos.unwrap_or(-1.0);
        let pause = |paused| {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().set_paused(paused).unwrap();
        };
        let poll_as_loaded = || {
            player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            player.poll();
        };

        let first = player.open(FILM);
        player.until("the film plays at its place", || position() > 60.2);
        pause(true);
        player.until("the film is paused", || playback().paused);
        let left = position();
        assert!((60.0..70.0).contains(&left), "{left}");

        // Paused, then a song, then back.
        let song = player.play_song("song.wav");
        poll_as_loaded();
        player.until("the song plays", || {
            (0.0..30.0).contains(&position()) && !playback().paused
        });
        player.return_to_film();
        player.settle();
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        let second = player.stream();
        assert_ne!(first, second, "the address opened once");
        player.until("the film is back at its place", || {
            (position() - left).abs() < 1.0 && playback().paused
        });
        assert_eq!(player.library.viewing.followed(), Some(second.clone()));
        assert_eq!(
            player.library.playing_item(&second).as_deref(),
            Some(FILM),
            "a phone still sees which film plays"
        );

        // Playing this time: it comes back playing, and its place moves on.
        pause(false);
        poll_as_loaded();
        player.until("the film goes on", || position() > left + 0.5);
        poll_as_loaded();
        player.return_to_film(); // the song
        poll_as_loaded();
        assert!(player.plays(&song));
        player.until("the song plays", || (0.0..30.0).contains(&position()));
        player.return_to_film();
        player.settle();
        player.until("the film plays on", || {
            position() > left + 0.4 && !playback().paused
        });
        poll_as_loaded();
        player.open_local("other.mkv");
        player.poll();
        let kept = player.library.model.borrow().home_movies[0].position;
        assert!(
            kept.is_some_and(|at| at > left + 0.4),
            "the place stood still at {kept:?}"
        );
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_whose_server_is_away_stays_parked_for_another_try() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea")]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let handler = Rc::clone(&player.played);
        player.library.set_on_played(Rc::new(move |lane| {
            assert_eq!(lane, MediaLane::Video);
            handler.set(handler.get() + 1);
        }));
        let first = player.open(FILM);
        player.poll_at(50.0);
        let song = player.play_song("song.wav");
        player.poll();
        player.played.set(0);

        server.host.away.store(true, Ordering::SeqCst);
        player.return_to_film();
        player.settle();
        let message = player.library.notice.text().to_string();
        assert!(!message.is_empty(), "the viewer is told why");
        assert_eq!(player.told(&message), 1, "once: {:?}", player.toasts);
        assert!(player.plays(&song), "the song goes on");
        assert_eq!(player.lanes(), (MediaLane::Music, Some(MediaLane::Video)));
        assert_eq!(player.played.get(), 0, "the page on screen stays");

        server.host.away.store(false, Ordering::SeqCst);
        player.return_to_film();
        player.settle();
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        assert_ne!(player.stream(), first);
        assert_eq!(player.library.viewing.followed(), Some(player.stream()));
        assert_eq!(player.played.get(), 1, "the film is on screen");
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_parked_under_an_expired_sign_in_comes_back_for_its_own_account_only() {
    on_gtk_thread(|| {
        for same_account in [true, false] {
            let server = Server::start(vec![film(FILM, "A Night at Sea")]);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::start(&server, folder.path());
            player.open(FILM);
            player.poll_at(50.0);
            player.play_song("song.wav");
            player.poll();

            server.host.expired.store(true, Ordering::SeqCst);
            player.return_to_film();
            player.settle();
            assert!(!player.library.is_signed_in());
            let message = "Your Jellyfin sign-in has expired. Sign in again.";
            assert_eq!(player.told(message), 1, "{:?}", player.toasts);
            assert_eq!(player.lanes(), (MediaLane::Music, Some(MediaLane::Video)));
            player.return_to_film();
            player.settle();
            assert_eq!(player.lanes(), (MediaLane::Music, Some(MediaLane::Video)));
            assert!(player.library.notice.text().starts_with("Sign in"));

            server.host.expired.store(false, Ordering::SeqCst);
            let account = if same_account { 1 } else { 2 };
            server.host.account.store(account, Ordering::SeqCst);
            player.sign_in(&server);
            if same_account {
                player.return_to_film();
                player.settle();
                assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
                assert_eq!(player.library.viewing.followed(), Some(player.stream()));
            } else {
                assert_eq!(player.lanes(), (MediaLane::Music, None));
            }
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_the_client_no_longer_lists_comes_back_in_the_same_edition() {
    on_gtk_thread(|| {
        let mut two = film(FILM, "A Night at Sea");
        two["MediaSourceCount"] = 2.into();
        let server = Server::start(vec![two, film(OTHER, "Harbour")]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        player.open(FILM);
        player.poll_at(50.0);
        player.play_song("song.wav");
        player.poll();
        // The new policy starts from an empty catalogue, and the film is not on its shelves.
        server.change(FILM, |item| item["Unlisted"] = true.into());
        player.library.set_show_adult(true);
        player.settle();
        server.host.lines.lock().unwrap().clear();
        player.return_to_film();
        player.settle();
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        assert_eq!(player.library.viewing.followed(), Some(player.stream()));
        let lines = server.host.lines.lock().unwrap().join("\n");
        assert!(
            lines.contains("edit1") && !lines.contains("edit2"),
            "{lines}"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_the_viewer_opens_while_the_film_is_on_its_way_wins() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let wait_for_the_server = || {
            server.host.lines.lock().unwrap().clear();
            server.host.slow.store(true, Ordering::SeqCst);
            player.return_to_film();
            player.until("the server is asked for the film", || {
                let lines = server.host.lines.lock().unwrap();
                lines.iter().any(|line| line.contains("PlaybackInfo"))
            });
        };
        let park = || {
            let spent = player.open(FILM);
            player.poll_at(50.0);
            player.play_song("song.wav");
            player.poll();
            spent
        };

        // Another album: the film stays parked under the address it had.
        let spent = park();
        wait_for_the_server();
        let album = player.play_song("another album.wav");
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        assert!(player.plays(&album));
        assert_eq!(
            crate::music_lane::parked_summary(&player.state.borrow()).map(|parked| parked.0),
            Some(MediaLane::Video)
        );

        // A local film.
        wait_for_the_server();
        let local = player.open_local("local.mkv");
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        assert!(player.plays(&local));

        // Another film of the library.
        assert_ne!(park(), spent);
        wait_for_the_server();
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        server.host.slow.store(false, Ordering::SeqCst);
        player.settle();
        let playing = player.library.playing_item(&player.stream());
        assert_eq!(playing.as_deref(), Some(OTHER));
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_left_in_the_middle_here_is_listed_with_its_place_also_after_a_restart() {
    on_gtk_thread(|| {
        let mut episode = film(EPISODE, "The Lighthouse");
        episode["Type"] = "Episode".into();
        episode["SeriesName"] = "Tides".into();
        episode["SeriesId"] = "51d0a6ed629f4ef78fbe19b4c45195ff".into();
        episode["ParentIndexNumber"] = 1.into();
        episode["IndexNumber"] = 3.into();
        let elsewhere = "51d0a6ed629f4ef78fbe19b4c451952e";
        let server = Server::start(vec![
            film(FILM, "A Night at Sea"),
            reported(film(elsewhere, "Seen on the TV"), 30.0),
            episode,
        ]);
        let folder = tempfile::tempdir().unwrap();
        {
            let player = Player::start(&server, folder.path());
            // What another client reported was there before and stays.
            player.continues(&[(elsewhere, 30)]);
            player.leave_at(FILM, 50.0);
            player.continues(&[(FILM, 50), (elsewhere, 30)]);
        }
        {
            let player = Player::start(&server, folder.path());
            player.continues(&[(FILM, 50), (elsewhere, 30)]);
            // The store counts in seconds; the later one must be the latest.
            std::thread::sleep(Duration::from_millis(1100));
            player.leave_at(EPISODE, 70.0);
            player.continues(&[(EPISODE, 70), (FILM, 50), (elsewhere, 30)]);
            assert_eq!(player.library.model.borrow().home_movies[0].title, "Tides");

            // Watched to the end: nothing is left to continue.
            let stream = player.open(FILM);
            player.poll_at(LENGTH);
            player.library.reached_end(&stream);
            player.settle();
            player.continues(&[(EPISODE, 70), (elsewhere, 30)]);
        }
        Player::start(&server, folder.path()).continues(&[(EPISODE, 70), (elsewhere, 30)]);
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_episode_to_continue_is_drawn_with_the_cover_of_its_series() {
    on_gtk_thread(|| {
        let series = "51d0a6ed629f4ef78fbe19b4c45195ff";
        let mut episode = reported(film(EPISODE, "The Lighthouse"), 30.0);
        episode["Type"] = "Episode".into();
        episode["SeriesName"] = "Tides".into();
        episode["SeriesId"] = series.into();
        episode["ImageTags"] = json!({"Primary":"still"});
        episode["SeriesPrimaryImageTag"] = "cover".into();
        let server = Server::start(vec![episode]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        player.library.show_overview();
        player.settle();
        let entry = player.library.model.borrow().overview[0].clone();
        let row = player.library.cinema_row(&entry);
        assert!(find_picture(&row, series).is_some());
        assert!(find_picture(&row, EPISODE).is_none());
        let asked = |id: &str| {
            let lines = server.host.lines.lock().unwrap();
            let path = format!("/Items/{id}/Images/Primary");
            lines.iter().any(|line| line.contains(&path))
        };
        assert!(asked(series));
        // Its own still is wide, and that is for the screen.
        player.until("the still", || asked(EPISODE));
    });
}

/// A long history takes several requests: what is new must not wait for them.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn recently_added_is_asked_for_before_the_history() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea")]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        server.host.lines.lock().unwrap().clear();
        player.library.show_overview();
        player.settle();
        let lines = server.host.lines.lock().unwrap();
        let asked = |order: &str| {
            lines
                .iter()
                .position(|line| line.contains("/Items?") && line.contains(order))
                .unwrap_or_else(|| panic!("no request by {order}: {lines:?}"))
        };
        assert!(asked("DateCreated") < asked("DatePlayed"), "{lines:?}");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_with_two_editions_keeps_its_place_on_the_shelves() {
    on_gtk_thread(|| {
        let two_editions = |id: &str, name: &str| {
            let mut film = film(id, name);
            film["MediaSourceCount"] = 2.into();
            film
        };
        let server = Server::start(vec![
            two_editions(FILM, "A Night at Sea"),
            reported(two_editions(OTHER, "Harbour"), 30.0),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        player.continues(&[(OTHER, 30)]);
        player.leave_at(FILM, 50.0);
        player.continues(&[(FILM, 50), (OTHER, 30)]);
        let stream = player.open(OTHER);
        player.poll_at(LENGTH);
        player.library.reached_end(&stream);
        player.settle();
        player.continues(&[(FILM, 50)]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_goes_on_in_its_edition_when_the_server_lists_another_one_first() {
    on_gtk_thread(|| {
        let mut two = film(FILM, "A Night at Sea");
        two["MediaSourceCount"] = 2.into();
        let server = Server::start(vec![two]);
        let folder = tempfile::tempdir().unwrap();
        Player::start(&server, folder.path()).leave_at(FILM, 50.0);
        server.change(FILM, |item| item["LastEditionFirst"] = true.into());
        let player = Player::start(&server, folder.path());
        player.continues(&[(FILM, 50)]);
        server.host.lines.lock().unwrap().clear();
        player.open(FILM);
        let lines = server.host.lines.lock().unwrap().join("\n");
        assert!(
            lines.contains("edit1") && !lines.contains("edit2"),
            "{lines}"
        );
        // Also when it is started over on its page.
        server.host.lines.lock().unwrap().clear();
        player.press_on_page(FILM, "Play from beginning");
        let lines = server.host.lines.lock().unwrap().join("\n");
        assert!(
            lines.contains("edit1") && !lines.contains("edit2"),
            "{lines}"
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_film_page_opens_the_chapter_or_the_beginning_and_not_the_kept_place() {
    on_gtk_thread(|| {
        let mut sea = film(FILM, "A Night at Sea");
        sea["Chapters"] = json!([
            {"Name":"Harbour","StartPositionTicks":0},
            {"Name":"Storm","StartPositionTicks":(20.0 * TICKS) as u64}
        ]);
        let server = Server::start(vec![sea]);
        let folder = tempfile::tempdir().unwrap();
        for (button, from, private) in [
            ("Play from beginning", 0.0, false),
            ("Storm", 20.0, false),
            ("Storm", 20.0, true),
        ] {
            Player::start(&server, folder.path()).leave_at(FILM, 60.0);
            let player = Player::start(&server, folder.path());
            player.continues(&[(FILM, 60)]);
            let silent = [("ao".to_owned(), "null".to_owned())];
            let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
            mpv.start_event_pump();
            player.state.borrow_mut().mpv = Some(mpv);
            if private {
                crate::playback::set_private_session(&mut player.state.borrow_mut(), true);
                player.poll();
            }

            player.press_on_page(FILM, button);
            let position = || {
                let state = player.state.borrow();
                let mpv = state.mpv.as_ref().unwrap();
                mpv.observed_playback_state().time_pos
            };
            player.until("the film opens", || position().is_some());
            let first = position().unwrap();
            player.until("the film plays", || position().is_some_and(|at| at > first));
            let at = position().unwrap();
            assert!(
                (from..from + 15.0).contains(&at),
                "{button}, private {private}: opened at {at}"
            );

            // The place kept afterwards is where the film was left, and none in private.
            player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
            player.poll();
            player.open_local("other.mkv");
            player.poll();
            let kept = Player::start(&server, folder.path()).on_home();
            let kept = kept.first().map_or(0.0, |(_, at)| *at as f64);
            let left = if private { 60.0 } else { from };
            assert!(
                (left..left + 30.0).contains(&kept),
                "{button}, private {private}: kept {kept}"
            );
        }
        server.never_heard_of_playback();
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_session_and_the_content_policy_keep_places_off_the_shelves() {
    on_gtk_thread(|| {
        let server = Server::start(vec![
            film(FILM, "A Night at Sea"),
            reported(film(OTHER, "Harbour"), 30.0),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        player.leave_at(FILM, 50.0);
        player.continues(&[(FILM, 50), (OTHER, 30)]);

        crate::playback::set_private_session(&mut player.state.borrow_mut(), true);
        player.poll();
        player.continues(&[]);
        player.leave_at(OTHER, 90.0);
        player.library.show_overview();
        player.settle();
        player.continues(&[]);
        crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
        player.poll();
        player.continues(&[(FILM, 50), (OTHER, 30)]);

        // The server labels the film for adults, which this session does not show.
        server.change(FILM, |item| item["Tags"] = json!(["Adult"]));
        Player::start(&server, folder.path()).continues(&[(OTHER, 30)]);

        // Clearing the history takes the places kept here and leaves the server's.
        server.change(FILM, |item| item["Tags"] = json!([]));
        let player = Player::start(&server, folder.path());
        player.continues(&[(FILM, 50), (OTHER, 30)]);
        assert!(player.library.clear_viewing(&[]));
        player.settle();
        player.continues(&[(OTHER, 30)]);
        server.never_heard_of_playback();
    });
}

/// The folders are known a moment after the shelves (#1741).
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_of_a_hidden_folder_leaves_home_and_up_next_keeps_it() {
    on_gtk_thread(|| {
        let inside = |id: &str, folder: &str, seconds: f64| {
            let mut film = reported(film(id, id), seconds);
            film["ParentId"] = folder.into();
            film
        };
        let (trips, beach) = (format!("{:032x}", 0x71), format!("{:032x}", 0x72));
        let films = vec![
            inside(FILM, &trips, 60.0),
            inside(OTHER, &beach, 50.0),
            inside(EPISODE, &beach, 0.0),
        ];
        let server = Server::start(films);
        *server.host.all_folders.lock().unwrap() = vec![
            json!({"Id":trips,"Name":"Trips","Type":"Folder","IsFolder":true}),
            json!({"Id":beach,"ParentId":trips,"Name":"Beach","Type":"Folder","IsFolder":true,
                "Tags":["Adult"]}),
        ];
        server.host.slow_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let shown = || {
            let model = player.library.model.borrow();
            let ids = |rows: &[Value]| -> Vec<String> {
                let ids = rows.iter().filter_map(|row| row["id"].as_str());
                ids.map(str::to_owned).collect()
            };
            let home = model.home_movies.iter().map(|film| film.id.clone());
            (
                ids(&model.shelves.continuing),
                ids(&model.shelves.recent),
                home.collect::<Vec<_>>(),
            )
        };
        let list = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect::<Vec<_>>();
        let asked = |what: &str| {
            let lines = server.host.lines.lock().unwrap();
            lines.iter().filter(|line| line.contains(what)).count()
        };
        // Recently Added of all kinds, and of films alone.
        let filled = || {
            let lines = server.host.lines.lock().unwrap();
            let lists = lines
                .iter()
                .filter(|line| line.contains("sortBy=DateCreated"));
            let (all, films): (Vec<_>, Vec<_>) = lists.partition(|line| line.contains("Episode"));
            (all.len(), films.len())
        };
        // The shelves have arrived, but no title is offered before the first folder check.
        assert_eq!(shown(), (list(&[]), list(&[]), list(&[])));
        // A choice made before the policy change proves just this title by id.
        let film = ChosenVideo {
            id: FILM.to_owned(),
            version: None,
            folder: vec![FILM.to_owned(), OTHER.to_owned()],
            picked: None,
        };
        let start = VideoStart::Resume(0.0);
        player.library.open_choice(film, start, None);
        player.settle();
        let (first, before) = (player.stream(), filled());

        server.host.slow_folders.store(false, Ordering::SeqCst);
        let rest = (list(&[FILM]), list(&[]), list(&[FILM]));
        player.until("Home has only the open one", || shown() == rest);
        player.settle();
        let since = Instant::now();
        player.until("a while", || since.elapsed() > Duration::from_secs(1));
        assert_eq!(shown(), rest);
        assert_eq!(filled(), (before.0 + 1, before.1 + 1), "filled up once");
        assert_eq!(asked(FOLDER_LIST), 1);

        // The film that is open goes on, and so does the hidden one that is its next row.
        assert_eq!(player.stream(), first);
        assert_eq!(player.state.borrow().playlist.list().items().len(), 2);
        assert!(crate::playlist_ops::advance_playlist_on_eof(&player.state));
        player.settle();
        player.until("the next row opens", || player.stream() != first);
        let row = okp_core::jellyfin::resume_pin(&player.stream());
        let (_, item, _) = row.expect("it is a row of the server");
        assert_eq!(item.simple().to_string(), OTHER);
        assert_ne!(
            player.state.borrow().media_load_state,
            network_media::MediaLoadState::Failed
        );
    });
}

/// The viewer clears the history while the folders are not known yet.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_of_a_hidden_folder_leaves_home_also_after_the_history_was_cleared() {
    on_gtk_thread(|| {
        let mut hidden = reported(film(OTHER, "Harbour"), 50.0);
        hidden["ParentId"] = format!("{:032x}", 0x72).into();
        let server = Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0), hidden]);
        *server.host.all_folders.lock().unwrap() = vec![json!({"Id":format!("{:032x}", 0x72),
            "Name":"Beach","Type":"Folder","IsFolder":true,"Tags":["Adult"]})];
        server.host.slow_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let home = || {
            let model = player.library.model.borrow();
            let films = model.home_movies.iter();
            films.map(|film| film.id.clone()).collect::<Vec<_>>()
        };
        assert!(home().is_empty());
        assert!(player.library.clear_viewing(&[]));
        player.settle();
        assert!(home().is_empty(), "nobody knows yet");
        server.host.slow_folders.store(false, Ordering::SeqCst);
        player.until("the hidden one is gone", || home() == [FILM]);
    });
}

/// A search on the overview is open when the folders are known.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_of_a_hidden_folder_leaves_the_open_search_too() {
    on_gtk_thread(|| {
        let mut hidden = reported(film(OTHER, "Harbour at Night"), 50.0);
        hidden["ParentId"] = format!("{:032x}", 0x72).into();
        let server = Server::start(vec![reported(film(FILM, "Old Harbour"), 60.0), hidden]);
        *server.host.all_folders.lock().unwrap() = vec![json!({"Id":format!("{:032x}", 0x72),
            "Name":"Beach","Type":"Folder","IsFolder":true,"Tags":["Adult"]})];
        server.host.slow_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let found = || {
            let model = player.library.model.borrow();
            let found = model.found.as_ref().filter(|found| !found.searching);
            let mut ids: Vec<_> =
                found.map_or_else(Vec::new, |found| found.ids().into_iter().collect());
            ids.sort();
            ids
        };
        player.library.toolbar.filter.set_text("Harbour");
        player.settle();
        assert!(found().is_empty());
        server.host.slow_folders.store(false, Ordering::SeqCst);
        player.until("only the open film is found", || found() == [FILM]);
        let lines = server.host.lines.lock().unwrap();
        let searches = lines.iter().filter(|line| line.contains("searchTerm="));
        assert!(searches.count() > 0);
    });
}

/// The client gives no cover of what a folder hides. The film can be back later.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_is_back_from_a_hidden_folder_asks_for_its_cover_again() {
    on_gtk_thread(|| {
        let mut other = reported(film(OTHER, "Harbour"), 50.0);
        other["ImageTags"] = json!({"Primary":"cover"});
        let server = Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0), other]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            let covers = lines.iter().filter(|line| line.contains("/Images/"));
            covers.filter(|line| line.contains(OTHER)).count()
        };
        // This server has no picture to give.
        player.until("the cover is asked for", || asked() > 0);
        player.settle();
        let before = asked();
        let with = player.library.model.borrow().shelves.continuing.clone();
        let without: Vec<_> = with
            .iter()
            .filter(|row| row["id"] != OTHER)
            .cloned()
            .collect();
        let show = |rows: &[Value]| {
            let turn = player.library.shelf_turn.get();
            let reply = json!({"home":{"continuing":rows,"recent":[]}});
            player.library.take_shelf(turn, &reply);
            player.settle();
        };
        show(&with);
        assert_eq!(asked(), before, "it is still listed");
        show(&without);
        show(&with);
        assert!(asked() > before);
    });
}

/// Recently Added never listed it, so there is nothing to read again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_is_only_continued_leaves_home_with_its_hidden_folder() {
    on_gtk_thread(|| {
        let mut hidden = reported(film(OTHER, "Harbour"), 50.0);
        hidden["ParentId"] = format!("{:032x}", 0x72).into();
        hidden["Unlisted"] = true.into();
        let server = Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0), hidden]);
        *server.host.all_folders.lock().unwrap() = vec![json!({"Id":format!("{:032x}", 0x72),
            "Name":"Beach","Type":"Folder","IsFolder":true,"Tags":["Adult"]})];
        server.host.slow_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let home = || {
            let model = player.library.model.borrow();
            let films = model.home_movies.iter();
            films.map(|film| film.id.clone()).collect::<Vec<_>>()
        };
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            let shelves = lines.iter().filter(|line| !line.contains("/Images/"));
            shelves.count()
        };
        assert!(home().is_empty());
        player.until("the folders are asked for", || {
            let lines = server.host.lines.lock().unwrap();
            lines.iter().any(|line| line.contains(FOLDER_LIST))
        });
        let before = asked();
        server.host.slow_folders.store(false, Ordering::SeqCst);
        player.until("the hidden one is gone", || home() == [FILM]);
        player.settle();
        assert_eq!(asked(), before, "nobody was asked for that");
    });
}

/// #1531 for the films of the library: a place that is saved changes its card and nothing else.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_new_place_changes_home_in_place() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")]);
        let folder = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
            history: crate::tests::history_of(
                folder.path(),
                "one",
                &[("Local", 900.0, 1), ("Another", 600.0, 2)],
            ),
            ..PlayerState::default()
        }));
        let window = gtk::ApplicationWindow::builder()
            .default_width(1000)
            .default_height(420)
            .build();
        let toast = Rc::new(crate::StatusToast::new());
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        let library = Rc::clone(&surface.library);
        let player = Player::with(&server, folder.path(), Rc::clone(&state), library);
        player.leave_at(FILM, 20.0);
        surface.open_browse(IdlePage::Welcome, &window, Rc::clone(&state), toast);
        settle_main_loop(40);

        let cards = || {
            crate::tests::descendants_with_class(
                surface.widget().upcast_ref(),
                "okp-home-movie-card",
            )
        };
        let progress = |card: &gtk::Widget| {
            crate::tests::find_descendant::<gtk::ProgressBar>(card).map(|bar| bar.fraction())
        };
        let before = cards();
        assert_eq!(before.len(), 2);
        assert!((progress(&before[0]).expect("a place") - 20.0 / LENGTH).abs() < 0.01);
        settle_main_loop(40);
        let scroll = scroll_of(&surface);
        let place = scroll.upper() - scroll.page_size();
        assert!(place > 0.0, "Home is higher than the window");

        // While something else plays, the film's new place arrives.
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.settle();
        surface.open_browse(
            IdlePage::Welcome,
            &window,
            Rc::clone(&state),
            Rc::new(crate::StatusToast::new()),
        );
        settle_main_loop(20);
        let before = cards();
        assert!(before[1].grab_focus());
        scroll_to(&surface, place);
        player.poll_at(80.0);
        player.library.follow_playback(None, None, false);
        player.settle();
        settle_main_loop(20);
        let after = cards();
        assert_eq!(after, before, "the cards are the same widgets");
        assert!((progress(&after[0]).expect("a place") - 80.0 / LENGTH).abs() < 0.01);
        assert_eq!(
            gtk::prelude::RootExt::focus(&window),
            Some(after[1].clone()),
            "the keyboard focus stays"
        );
        assert_eq!(scroll_of(&surface).value(), place, "Home does not scroll");
        window.destroy();
    });
}

fn scroll_of(surface: &EmptySurface) -> gtk::Adjustment {
    surface
        .welcome_host
        .first_child()
        .and_downcast::<gtk::ScrolledWindow>()
        .expect("Home scrolls")
        .vadjustment()
}

fn scroll_to(surface: &EmptySurface, place: f64) {
    scroll_of(surface).set_value(place);
    settle_main_loop(10);
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_video_without_a_picture_gives_no_frame_while_any_video_plays() {
    on_gtk_thread(|| {
        let mut bare = film(FILM, "A Night at Sea");
        bare["ImageTags"] = json!({});
        let server = Server::start(vec![bare]);
        let folder = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let library = LibrarySurface::new(Rc::clone(&state));
        let player = Player::signed_out(folder.path(), state, library);
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            lines.iter().any(|line| line.contains("/PlaybackInfo"))
        };
        // Not from Jellyfin: the library does not follow it.
        player.state.borrow_mut().current_url = Some("https://example.com/clip.mp4".to_owned());
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
        player.poll();
        player.sign_in(&server);
        player.poll();
        let model = player.library.model.borrow();
        assert_eq!(model.still_queue, [FILM], "it waits for its frame");
        drop(model);
        assert!(!asked(), "the video that plays has the machine for itself");

        player.state.borrow_mut().current_url = None;
        player.poll();
        player.until("the frame is asked for", asked);
        player.settle();
    });
}

/// Whether the one film with a place in the documents of `folder` was finished, and its place.
fn kept(folder: &Path) -> (bool, f64) {
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("jellyfin-viewing-v1-"))
            {
                let document: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                let mark = &document["marks"][0];
                return (mark["finished"] == true, mark["position"].as_f64().unwrap());
            }
        }
    }
    panic!("no place was kept");
}

/// #1760: with a real engine. The address of a film opens once, so a repeat stays in it.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_that_repeats_goes_on_in_its_open_stream_and_was_watched() {
    use okp_core::playlist::RepeatMode;
    on_gtk_thread(|| {
        let media = matroska(LENGTH as u32, "eng");
        let server = Server::start_with(vec![film(FILM, "One")], media);
        for mode in [RepeatMode::One, RepeatMode::All] {
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            player.state.borrow_mut().playlist.set_repeat(mode);
            let stream = player.stream();
            let toast = crate::StatusToast::new();
            let place = || {
                let state = player.state.borrow();
                state
                    .mpv
                    .as_ref()
                    .unwrap()
                    .observed_playback_state()
                    .time_pos
            };
            // As the window does, five times a second.
            let look = || {
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                crate::playlist_ops::poll_playlist(&player.state);
                crate::playlist_ops::sync_round(&player.state, Instant::now());
            };
            let slot = okp_core::hand_picked_tracks::TrackSlot::Subtitle;
            assert!(crate::file_choices::pick_track(
                &player.state,
                slot,
                Some(2)
            ));
            player.until("the full text is on", || subtitle_on(&player) == Some(2));
            look();
            for _ in 0..2 {
                player.poll_at(LENGTH - 0.5);
                crate::playback::seek_absolute(&player.state, LENGTH - 1.5);
                player.until("the end comes near", || {
                    look();
                    place().is_some_and(|at| at > LENGTH - 2.0)
                });
                player.until("it begins again", || {
                    look();
                    place().is_some_and(|at| at > 0.1 && at < 60.0)
                });
                player.settle();
                assert_eq!(player.library.viewing.followed(), Some(stream.clone()));
                assert_eq!(kept(folder.path()), (true, 0.0), "{mode:?}");
                assert_eq!(subtitle_on(&player), Some(2), "the choice stays");
            }
            // The next round has only begun: what was seen stays seen, also after the film closes.
            player.poll_at(5.0);
            assert_eq!(kept(folder.path()), (true, 0.0), "{mode:?}");
            player.library.follow_playback(None, None, false);
            player.settle();
            assert_eq!(kept(folder.path()), (true, 0.0), "{mode:?}");
            let state = player.state.borrow();
            assert_eq!(
                state.media_load_state,
                network_media::MediaLoadState::Playing
            );
            assert_eq!(state.current_url.as_deref(), Some(stream.as_str()));
        }
    });
}

/// With a real engine and the polls of the window: a seek to the end ends the file before it has
/// arrived, and the film was watched all the same.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_that_is_moved_to_its_end_was_watched() {
    on_gtk_thread(|| {
        let media = matroska(LENGTH as u32, "eng");
        let server = Server::start_with(vec![film(FILM, "One")], media);
        for beyond in [0.0, 5.0] {
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            open_on_page(&player, &[FILM]);
            film_has_loaded(&player);
            let toast = crate::StatusToast::new();
            let polled = Cell::new(Instant::now());
            // Five times a second.
            let look = || {
                if polled.get().elapsed() < Duration::from_millis(200) {
                    return;
                }
                polled.set(Instant::now());
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                crate::playlist_ops::refresh_history(&player.state);
                crate::playlist_ops::poll_playlist(&player.state);
                crate::playlist_ops::sync_round(&player.state, Instant::now());
            };
            let since = Instant::now();
            player.until("it plays", || {
                look();
                since.elapsed() > Duration::from_secs(1)
            });
            assert!(player.library.viewing.followed().is_some());
            assert!(crate::playback::seek_absolute(
                &player.state,
                LENGTH + beyond
            ));
            player.until("it ends", || {
                look();
                player.library.viewing.followed().is_none()
            });
            player.settle();
            assert_eq!(kept(folder.path()), (true, 0.0), "{beyond} s beyond");
        }
    });
}

/// #1760: a private session sends nothing of a round and keeps nothing.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_that_repeats_in_a_private_session_leaves_no_trace() {
    on_gtk_thread(|| {
        let server = Server::start(vec![film(FILM, "One")]);
        let folder = tempfile::tempdir().unwrap();
        let player = start_player(&server, folder.path());
        crate::playback::switch_private_session(&player.state);
        player.poll_at(0.0);
        open_on_page(&player, &[FILM]);
        film_has_loaded(&player);
        let mode = okp_core::playlist::RepeatMode::One;
        player.state.borrow_mut().playlist.set_repeat(mode);
        let toast = crate::StatusToast::new();
        let place = || {
            let state = player.state.borrow();
            state
                .mpv
                .as_ref()
                .unwrap()
                .observed_playback_state()
                .time_pos
        };
        let look = || {
            crate::track_popovers::drain_mpv_events(&player.state, &toast);
            crate::playlist_ops::sync_round(&player.state, Instant::now());
        };
        look();
        player.poll_at(LENGTH - 0.5);
        crate::playback::seek_absolute(&player.state, LENGTH - 1.5);
        player.until("the end comes near", || {
            look();
            place().is_some_and(|at| at > LENGTH - 2.0)
        });
        player.until("it begins again", || {
            look();
            place().is_some_and(|at| at > 0.1 && at < 60.0)
        });
        player.settle();
        assert_eq!(player.library.viewing.followed(), None);
        server.never_heard_of_playback();
        assert!(
            player
                .state
                .borrow()
                .history
                .repeat_choices(&PlaylistItem::Url(player.stream()))
                .is_none()
        );
    });
}

/// #1762: with a real engine and the polls in the order of the window. The server goes away and
/// the viewer seeks: the place that was played is kept, not the target and not the end.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_that_is_cut_short_says_so_and_stays_in_front() {
    use okp_core::playlist::RepeatMode;
    on_gtk_thread(|| {
        // More than the engine and the system hold on the way.
        let media = matroska(1800, "eng");
        for (mode, paused, hangs) in [
            (RepeatMode::Off, false, false),
            (RepeatMode::Off, false, true),
            (RepeatMode::One, false, false),
            (RepeatMode::One, true, false),
        ] {
            let what = format!("{mode:?}, paused {paused}, hangs {hangs}");
            let films = vec![film(FILM, "One"), film(OTHER, "Two")];
            let server = Server::start_with(films, media.clone());
            let folder = tempfile::tempdir().unwrap();
            let player = start_player(&server, folder.path());
            let small = [
                ("demuxer-max-bytes".to_owned(), "65536".to_owned()),
                ("demuxer-max-back-bytes".to_owned(), "0".to_owned()),
            ];
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().apply_options(&small).unwrap();
            drop(state);
            open_on_page(&player, &[FILM, OTHER]);
            film_has_loaded(&player);
            player.state.borrow_mut().playlist.set_repeat(mode);
            let stream = player.stream();
            let toast = crate::StatusToast::new();
            let poll = || {
                crate::track_popovers::drain_mpv_events(&player.state, &toast);
                crate::playlist_ops::refresh_history(&player.state);
                crate::playlist_ops::poll_playlist(&player.state);
                crate::playlist_ops::sync_round(&player.state, Instant::now());
            };
            let polls_for = |time: Duration| {
                let since = Instant::now();
                player.until("a while", || {
                    poll();
                    since.elapsed() > time
                });
            };
            let pause = |paused: bool| {
                let state = player.state.borrow();
                state.mpv.as_ref().unwrap().set_paused(paused).unwrap();
            };
            // Long enough for the place of a look at the start to be another one.
            polls_for(Duration::from_millis(1500));
            if paused {
                pause(true);
                polls_for(Duration::from_millis(300));
            }
            if hangs {
                server.host.hangs.store(true, Ordering::SeqCst);
            } else {
                server.host.away.store(true, Ordering::SeqCst);
            }
            assert!(crate::playback::seek_absolute(&player.state, 1500.0));
            if hangs {
                // A pause is saved at once, and the server has not refused the seek yet.
                for paused in [true, false] {
                    polls_for(Duration::from_millis(500));
                    assert_ne!(
                        player.state.borrow().media_load_state,
                        network_media::MediaLoadState::Failed
                    );
                    pause(paused);
                }
            }
            if paused {
                let keeps_its_place = || {
                    polls_for(Duration::from_secs(2));
                    let state = player.state.borrow();
                    let mpv = state.mpv.as_ref().unwrap();
                    let places = [mpv.observed_playback_state().time_pos, mpv.last_place()];
                    assert!(
                        places.iter().all(|at| at.is_some_and(|at| at < 60.0)),
                        "{what}: {places:?}"
                    );
                };
                keeps_its_place();
                pause(false);
                keeps_its_place();
                // libmpv itself stands still here for ever, because this file has no picture. With
                // one there is a card: see `a_refused_seek_never_tells_the_end_as_the_place`.
                continue;
            }
            player.until("the card", || {
                poll();
                player.state.borrow().media_load_state == network_media::MediaLoadState::Failed
            });
            polls_for(Duration::from_millis(300));
            // The end of another entry is not about this film.
            let current = player.state.borrow().current_engine_entry;
            assert!(current.is_some_and(|entry| entry > 0));
            assert!(!crate::playlist_ops::film_broke_off(
                &player.state,
                Some(0),
                None
            ));
            let state = player.state.borrow();
            let card = state.last_load_diagnostic.as_ref().unwrap();
            assert_eq!(card.message, okp_session::repeat_round::BROKE_OFF, "{what}");
            assert_eq!(state.current_url.as_deref(), Some(stream.as_str()));
            assert_eq!(state.playlist.list().current_index(), Some(0));
            let played = state.mpv.as_ref().and_then(okp_mpv::Mpv::last_place);
            let played = played.expect("the place");
            assert!(played > 0.6 && played < 60.0, "{what}: {played}");
            drop(state);
            // At once: the film can stay on its card, and the next open reads the place.
            player.settle();
            let (finished, place) = kept(folder.path());
            assert!(
                !finished && (place - played).abs() < 0.2,
                "{what}: {place}, not {played}"
            );
        }
    });
}

/// #1760: with a real engine and the polls of the window. A film without its folder opens again from
/// its row: at its beginning once it was watched, and where it broke off with Retry.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_film_without_its_folder_opens_again_from_its_row() {
    on_gtk_thread(|| {
        // More than the engine and the system hold on the way.
        let media = matroska(1800, "eng");
        for alone in [false, true] {
            let server = Server::start_with(vec![film(FILM, "One")], media.clone());
            opens_again_from_its_row(&server, alone);
        }
    });
}

fn opens_again_from_its_row(server: &Server, alone: bool) {
    use crate::playlist_ops as queue;
    use network_media::MediaLoadState::{Failed, Playing};
    let folder = tempfile::tempdir().unwrap();
    let player = start_player(server, folder.path());
    let small = [
        ("demuxer-max-bytes".to_owned(), "65536".to_owned()),
        ("demuxer-max-back-bytes".to_owned(), "0".to_owned()),
    ];
    let state = player.state.borrow();
    state.mpv.as_ref().unwrap().apply_options(&small).unwrap();
    drop(state);
    open_on_page(&player, &[FILM]);
    film_has_loaded(&player);
    let stream = player.stream();
    assert!(!okp_core::jellyfin::is_saved_playlist_stream(&stream));
    let toast = crate::StatusToast::new();
    let look = || {
        crate::track_popovers::drain_mpv_events(&player.state, &toast);
        queue::refresh_history(&player.state);
        queue::poll_playlist(&player.state);
        queue::sync_round(&player.state, Instant::now());
    };
    let place = || {
        let state = player.state.borrow();
        let mpv = state.mpv.as_ref().unwrap();
        mpv.observed_playback_state().time_pos
    };
    let failed = || player.state.borrow().media_load_state == Failed;
    // Until the next one is loaded, the engine still tells the clock of the one before it.
    let loaded = || player.state.borrow().media_load_state == Playing;
    let plays_at = |what: &str, from: f64, to: f64| {
        player.until(what, || {
            look();
            assert!(!failed(), "{what}");
            let on = player.state.borrow().current_url.as_deref() == Some(stream.as_str());
            let followed = player.library.viewing.followed().as_ref() == Some(&stream);
            on && loaded() && followed && place().is_some_and(|at| at > from && at < to)
        });
        player.settle();
        let followed = player.library.viewing.followed();
        assert_eq!(followed.as_ref(), Some(&stream), "{what}");
    };
    plays_at("it plays", 0.3, 60.0);
    if !alone {
        let song = folder.path().join("song.wav");
        fs::write(&song, wav(60)).unwrap();
        let mode = okp_core::playlist::QueueInsertMode::Append;
        let mut state = player.state.borrow_mut();
        let row = vec![PlaylistItem::Local(song.clone())];
        let current = PlaylistItem::Url(stream.clone());
        state.playlist.queue(row, mode, Some(&current));
        assert_eq!(state.playlist.list().len(), 2);
        drop(state);
        assert!(crate::playback::seek_absolute(&player.state, 1799.0));
        let next = |what: &str| {
            player.until(what, || {
                look();
                player.state.borrow().current_file.as_ref() == Some(&song)
                    && loaded()
                    && place().is_some_and(|at| at > 0.2 && at < 30.0)
            });
            player.settle();
            assert!(kept(folder.path()).0, "it was watched");
        };
        next("the next row");
        assert!(queue::jump_playlist_index(&player.state, 0));
        plays_at("a click on its row", 0.3, 60.0);
        assert!(kept(folder.path()).0, "it has only begun again");
        assert!(queue::jump_playlist_index(&player.state, 1));
        next("the other row");
        assert!(queue::navigate_playlist(&player.state, -1));
        plays_at("Previous", 0.3, 60.0);
        assert!(kept(folder.path()).0);
    }

    // Far enough from the beginning, so that a Retry from there is noticed.
    assert!(crate::playback::seek_absolute(&player.state, 20.0));
    plays_at("further on", 19.5, 60.0);
    server.host.away.store(true, Ordering::SeqCst);
    assert!(crate::playback::seek_absolute(&player.state, 1500.0));
    let card = |what: &str| {
        player.until(what, || {
            look();
            failed()
        });
        let state = player.state.borrow();
        assert_eq!(state.playlist.list().current_index(), Some(0), "{what}");
    };
    card("the card");
    let state = player.state.borrow();
    let played = state.mpv.as_ref().unwrap().last_place().unwrap();
    assert!(played > 19.5 && played < 60.0, "{played}");
    drop(state);
    queue::retry_failed_media(&player.state);
    assert!(!failed());
    card("another card");
    server.host.away.store(false, Ordering::SeqCst);
    queue::retry_failed_media(&player.state);
    // Its first place, and nothing of its beginning before it.
    player.until("Retry", || {
        look();
        place().is_some_and(|at| at > 0.0)
    });
    let at = place().unwrap();
    assert!(
        (at - played).abs() < 1.5,
        "alone {alone}: {at}, not {played}"
    );
    plays_at("Retry", played - 0.5, played + 5.0);
}

/// #1813: the bar of the window lies over the top of the page, and the message was under it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_reason_of_a_failed_sign_in_is_in_sight() {
    on_gtk_thread(|| {
        let _style = crate::tests::AppStylesheet::install();
        for (width, dark) in [(1100, false), (1100, true), (420, false)] {
            let folder = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
                ..PlayerState::default()
            }));
            let window = gtk::ApplicationWindow::builder()
                .default_width(width)
                .default_height(700)
                .build();
            let toast = Rc::new(crate::StatusToast::new());
            let surface = crate::build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
            window.set_child(Some(surface.widget()));
            surface
                .widget()
                .add_css_class(if dark { "is-dark" } else { "is-light" });
            window.present();
            surface.open_browse(crate::IdlePage::Library, &window, Rc::clone(&state), toast);
            let library = &surface.library;
            library.set_narrow(width < 600);
            let place = |widget: &gtk::Widget| {
                let bounds = widget.compute_bounds(surface.widget()).unwrap();
                (bounds.y(), bounds.y() + bounds.height())
            };
            let page = library.page.clone();
            let part = |class: &str| {
                let found = crate::tests::descendants_with_class(page.upcast_ref(), class);
                found.first().cloned().unwrap()
            };
            let cards = part("okp-library-source");
            crate::tests::settle_main_loop(20);
            let before = place(&cards).0;

            library.server_entry.set_text("");
            library.sign_in();
            crate::tests::settle_main_loop(20);
            let notice = part("okp-library-notice");
            assert!(notice.is_mapped());
            let (top, end) = place(&notice);
            let bar = place(surface.top_bar.bar.upcast_ref()).1;
            assert!(bar > 20.0, "the bar is there: {bar}");
            assert!(
                top >= bar,
                "{width}: {top} is under the bar, which ends at {bar}"
            );
            let card = place(&cards).0;
            assert!(
                card >= end,
                "{width}: the card is at {card}, the message ends at {end}"
            );
            assert!(card < end + 40.0, "{width}: no second gap for the bar");

            library.set_notice(None);
            crate::tests::settle_main_loop(20);
            assert_eq!(place(&cards).0, before);
            window.destroy();
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn filtering_a_gathered_page_appends_matches_without_replacing_existing_cards() {
    on_gtk_thread(|| {
        let server = Server::start(Vec::new());
        *server.host.more_views.lock().unwrap() = vec![json!({
            "Id":MOVIES,"Name":"Lists","Type":"CollectionFolder","CollectionType":"playlists"
        })];
        let rows = (1..=74).map(|n| {
            let name = if n == 1 || n == 74 { "River" } else { "Sea" };
            json!({"Id":format!("{n:032x}"),"Name":format!("{name} {n}"),"Type":"Folder","IsFolder":true,"ParentId":MOVIES})
        }).collect();
        server
            .host
            .folders
            .lock()
            .unwrap()
            .insert(MOVIES.to_owned(), rows);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let library = &player.library;
        library.open_root(MOVIES);
        player.settle();
        assert_eq!(library.model.borrow().path[0].entries.len(), 36);
        library.toolbar.filter.set_text("River");
        library
            .toolbar
            .filter
            .emit_by_name::<()>("search-changed", &[]);
        let first = library.grid.child_at_index(0).unwrap();
        player.settle();
        assert_eq!(library.model.borrow().path[0].entries.len(), 74);
        assert!(library.grid.child_at_index(1).is_some());
        assert_eq!(library.grid.child_at_index(0).unwrap(), first);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn folder_failure_shows_checked_home_rows_and_retry_in_the_window() {
    on_gtk_thread(|| {
        let mut hidden = reported(film(OTHER, "Hidden"), 50.0);
        hidden["ParentId"] = format!("{:032x}", 0x72).into();
        let server = Server::start(vec![reported(film(FILM, "Sea"), 60.0), hidden]);
        *server.host.all_folders.lock().unwrap() = vec![json!({"Id":format!("{:032x}", 0x72),
            "Name":"Beach","Type":"Folder","IsFolder":true,"Tags":["Adult"]})];
        server.host.fail_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let library = &player.library;
        player.until("checked Home and retry", || {
            library.more_button.is_visible() && !player.on_home().is_empty()
        });
        assert_eq!(player.on_home(), [(FILM.to_owned(), 60)]);
        assert_eq!(library.status.text(), RETRY_FOLDERS);
        server.host.fail_folders.store(false, Ordering::SeqCst);
        library.more_button.emit_clicked();
        player.until("folders known", || library.model.borrow().hidden_set > 0);
        assert!(!library.more_button.is_visible());
        assert_eq!(player.on_home(), [(FILM.to_owned(), 60)]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn interrupted_collection_page_offers_retry_without_losing_verified_cards() {
    on_gtk_thread(|| {
        let server = Server::start(Vec::new());
        *server.host.more_views.lock().unwrap() = vec![json!({
            "Id":MOVIES,"Name":"Collections","Type":"CollectionFolder","CollectionType":"boxsets"
        })];
        *server.host.folders.lock().unwrap() = HashMap::from([
            (
                MOVIES.to_owned(),
                vec![
                    json!({"Id":MUSIC,"Name":"River","Type":"BoxSet","IsFolder":true,"ParentId":MOVIES}),
                ],
            ),
            (MUSIC.to_owned(), vec![film(FILM, "Sea")]),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        server.host.bad_status.store(429, Ordering::SeqCst);
        let library = &player.library;
        library.open_root(MOVIES);
        player.settle();
        assert!(library.retry_pages.is_visible());
        assert!(library.status.text().contains("collection"));
        server.host.bad_status.store(0, Ordering::SeqCst);
        library
            .retry_pages
            .first_child()
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        player.settle();
        assert_eq!(library.model.borrow().path[0].entries[0]["title"], "River");
        assert!(!library.retry_pages.is_visible());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn failed_individual_folder_probe_leaves_a_working_retry_button() {
    on_gtk_thread(|| {
        let server = Server::start(vec![reported(film(FILM, "River"), 60.0)]);
        server.host.slow_folders.store(true, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path());
        let library = &player.library;
        server.host.bad_status.store(302, Ordering::SeqCst);
        server.host.fail_folders.store(true, Ordering::SeqCst);
        server.host.slow_folders.store(false, Ordering::SeqCst);
        player.until("individual check", || {
            server
                .host
                .lines
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("/Ancestors"))
        });
        player.settle();
        assert!(library.more_button.is_visible());
        assert_eq!(library.status.text(), RETRY_FOLDERS);
        server.host.fail_folders.store(false, Ordering::SeqCst);
        server.host.bad_status.store(0, Ordering::SeqCst);
        library.more_button.emit_clicked();
        player.until("folders known", || library.model.borrow().hidden_set > 0);
        assert_eq!(player.on_home(), [(FILM.to_owned(), 60)]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn forty_collections_can_continue_and_retry_without_reviving_a_refused_row() {
    on_gtk_thread(|| {
        for broken in [1, 37] {
            let server = Server::start(Vec::new());
            *server.host.more_views.lock().unwrap() = vec![json!({
                "Id":MOVIES,"Name":"Collections","Type":"CollectionFolder","CollectionType":"boxsets"
            })];
            let mut children = HashMap::new();
            let mut sets = Vec::new();
            for n in 0..40 {
                let id = if n == broken {
                    MUSIC.to_owned()
                } else {
                    format!("{:032x}", 0x500 + n)
                };
                sets.push(json!({"Id":id,"Name":format!("Set {n}"),"Type":"BoxSet","IsFolder":true,"ParentId":MOVIES}));
                children.insert(id, vec![film(FILM, "Sea")]);
            }
            children.insert(MOVIES.to_owned(), sets);
            *server.host.folders.lock().unwrap() = children;
            let folder = tempfile::tempdir().unwrap();
            let player = Player::start(&server, folder.path());
            server.host.bad_status.store(500, Ordering::SeqCst);
            let library = &player.library;
            library.open_root(MOVIES);
            player.settle();
            assert_eq!(library.more_button.label().as_deref(), Some("Load more"));
            library.more_button.emit_clicked();
            player.settle();
            let entries = || library.model.borrow().path[0].entries.clone();
            assert_eq!(entries().len(), 39);
            let refused = entries()[0].clone();
            server
                .host
                .refused
                .lock()
                .unwrap()
                .insert(refused["id"].as_str().unwrap().to_owned());
            library.open_folder(&refused);
            player.settle();
            assert_eq!(entries().len(), 38);
            server.host.bad_status.store(0, Ordering::SeqCst);
            let retry = library
                .retry_pages
                .first_child()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap();
            retry.emit_clicked();
            player.settle();
            let titles: Vec<_> = entries()
                .iter()
                .map(|row| row["title"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(
                titles,
                (1..40).map(|n| format!("Set {n}")).collect::<Vec<_>>()
            );
        }
    });
}
