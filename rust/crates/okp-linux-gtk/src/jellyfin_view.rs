//! OK Player III Library: the native Jellyfin browser (okp-core `jellyfin`).
//!
//! One `Jellyfin` client per window, driven through the same JSON envelope every shell
//! uses. Requests run one at a time off the main thread, in the order they were made;
//! replies land back here. Direct Play streams (`okpjellyfin://…`) open in the lane that
//! fits them: films and episodes in Video, songs in Music, so the two queues never mix.
//! Where the viewer is in a film is kept by [`crate::jellyfin_viewing`].

use self::pages::{Pages, SHELVED_ROWS, entry_place, library_folder};
use self::up_next::IncomingQueue;
use super::*;
use crate::jellyfin_viewing::{Playhead, RequestQueue, Viewing, ViewingPlace};
use okp_core::jellyfin::{Jellyfin, SubtitleFilm, SubtitleListing};
use okp_core::media_lanes::MediaLane;
use serde_json::{Value, json};
use std::rc::Weak;
use std::sync::atomic::{AtomicU64, Ordering};

/// Covers fetched per `artworks` request; the core rejects larger batches.
const ARTWORK_BATCH: usize = 6;
/// How often the client is asked whether it knows the hidden folders. It asks nobody for that.
const FOLDERS_POLL: Duration = Duration::from_millis(250);
/// Quick Connect status reads, the same cadence the macOS shell uses.
const QUICK_CONNECT_POLL: Duration = Duration::from_secs(5);
const COVER_WIDTH: i32 = 154;
const COVER_HEIGHT: i32 = 231;
const ALBUM_COVER_SIZE: i32 = 154;
const HOME_MOVIE_LIMIT: usize = 10;
const MUSIC_ALBUM_PAGE_LIMIT: usize = 200;
/// The longest queue made of a folder of videos.
const FOLDER_QUEUE: usize = 500;
/// A folder reads its next pages by itself up to this row, so that its queue is whole.
const FOLDER_READ_AHEAD: u64 = FOLDER_QUEUE as u64;

/// The size of a cover and the glyph that stands for it. Every library has covers of one shape,
/// that of a film poster, so that a page of several libraries has even rows. Only music is square.
fn card_cover_size(entry: &Value) -> (i32, i32, &'static str) {
    let kind = entry["kind"]
        .as_str()
        .or_else(|| entry["video"]["kind"].as_str())
        .unwrap_or("");
    if entry["cover"].is_string() {
        return (COVER_WIDTH, COVER_HEIGHT, "okp-video-x-generic-symbolic");
    }
    if matches!(kind, "MusicAlbum" | "MusicArtist" | "Audio") || entry["artists"].is_array() {
        (
            ALBUM_COVER_SIZE,
            ALBUM_COVER_SIZE,
            "okp-audio-x-generic-symbolic",
        )
    } else if matches!(kind, "Photo") {
        (COVER_WIDTH, COVER_HEIGHT, "okp-camera-photo-symbolic")
    } else if entry["folder"] == true {
        (COVER_WIDTH, COVER_HEIGHT, "okp-document-open-symbolic")
    } else {
        (COVER_WIDTH, COVER_HEIGHT, "okp-video-x-generic-symbolic")
    }
}

/// What happened after a Library item started playing, so the surface can get out of the way.
pub(crate) type PlayedHandler = Rc<dyn Fn(MediaLane)>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HomeMovieItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) year: Option<u64>,
    /// "S1 E3" for an episode, which `title` names by its series.
    pub(crate) episode: Option<String>,
    pub(crate) duration: Option<f64>,
    /// Where the film stopped; none when there is nothing to continue.
    pub(crate) position: Option<f64>,
    /// The item whose picture stands for it: an episode shows the cover of its series.
    pub(crate) cover: Option<String>,
    /// The server holds a backdrop for it: a still composed for a wide crop.
    pub(crate) backdrop: bool,
    /// It was begun, and is not one of the films that were added last.
    pub(crate) continues: bool,
    /// The kind of card in the New episodes rail, if it belongs to that rail.
    pub(crate) recent_kind: Option<HomeRecentKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeRecentKind {
    Episode,
    Video,
}

/// Where a film's backdrop is kept among the textures the Home handler receives.
pub(crate) fn backdrop_key(id: &str) -> String {
    format!("backdrop:{id}")
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteMusicAlbum {
    /// Other libraries that listed this album on the Music page.
    other_roots: Vec<String>,
    pub(crate) root_id: String,
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
    pub(crate) year: Option<u32>,
    pub(crate) genres: Vec<String>,
    pub(crate) overview: Option<String>,
    pub(crate) has_artwork: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteMusicTrack {
    pub(crate) id: String,
    pub(crate) disc: u32,
    pub(crate) number: Option<u32>,
    pub(crate) title: String,
    pub(crate) duration: Option<f64>,
}

type AlbumRead = (u64, String, String);
type TracksReady = Box<dyn FnOnce(Result<Vec<RemoteMusicTrack>, &str>)>;

pub(crate) type HomeMoviesHandler = Rc<dyn Fn(&[HomeMovieItem], &HashMap<String, gdk::Texture>)>;
pub(crate) type MusicAlbumsHandler =
    Rc<dyn Fn(&[RemoteMusicAlbum], &HashMap<String, gdk::Texture>)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibrarySort {
    /// The server's order (track order for albums).
    #[default]
    Default,
    NameAscending,
    NameDescending,
    YearNewest,
    YearOldest,
}

impl LibrarySort {
    const ALL: [LibrarySort; 5] = [
        LibrarySort::Default,
        LibrarySort::NameAscending,
        LibrarySort::NameDescending,
        LibrarySort::YearNewest,
        LibrarySort::YearOldest,
    ];

    fn label(self) -> &'static str {
        match self {
            LibrarySort::Default => "Default order",
            LibrarySort::NameAscending => "Name A–Z",
            LibrarySort::NameDescending => "Name Z–A",
            LibrarySort::YearNewest => "Newest first",
            LibrarySort::YearOldest => "Oldest first",
        }
    }
}

/// Entries of one folder page, ordered and filtered for display. Pure, so it is testable
/// without a server.
pub(crate) fn arrange_entries(entries: &[Value], filter: &str, sort: LibrarySort) -> Vec<Value> {
    let needle = filter.trim().to_lowercase();
    let mut shown: Vec<Value> = entries
        .iter()
        .filter(|entry| needle.is_empty() || entry_matches(entry, &needle))
        .cloned()
        .collect();
    let title = |entry: &Value| entry_title(entry).to_lowercase();
    let year = |entry: &Value| entry_year(entry).unwrap_or(0);
    match sort {
        LibrarySort::Default => {}
        LibrarySort::NameAscending => shown.sort_by_key(|a| title(a)),
        LibrarySort::NameDescending => shown.sort_by_key(|b| std::cmp::Reverse(title(b))),
        LibrarySort::YearNewest => shown.sort_by_key(|b| std::cmp::Reverse(year(b))),
        LibrarySort::YearOldest => shown.sort_by_key(|a| year(a)),
    }
    shown
}

fn entry_matches(entry: &Value, needle: &str) -> bool {
    // An episode under the name of its show is still found by its own.
    if [
        entry_title(entry),
        entry["video"]["title"].as_str().unwrap_or(""),
    ]
    .iter()
    .any(|title| title.to_lowercase().contains(needle))
    {
        return true;
    }
    entry["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|artist| artist.to_lowercase().contains(needle))
}

fn entry_title(entry: &Value) -> &str {
    entry["title"]
        .as_str()
        .or_else(|| entry["video"]["title"].as_str())
        .unwrap_or("")
}

fn entry_year(entry: &Value) -> Option<u64> {
    entry["year"]
        .as_u64()
        .or_else(|| entry["video"]["year"].as_u64())
}

/// What the filter shows: the rows of the open page that match, then the videos the server
/// found deeper inside.
fn filtered_entries(
    entries: &[Value],
    filter: &str,
    found: &[Value],
    sort: LibrarySort,
) -> Vec<Value> {
    let mut shown = arrange_entries(entries, filter, LibrarySort::Default);
    let listed: HashSet<_> = shown.iter().map(|row| row["id"].clone()).collect();
    let deeper = found.iter().filter(|row| !listed.contains(&row["id"]));
    shown.extend(deeper.cloned());
    arrange_entries(&shown, "", sort)
}

/// A video that a search listed, as a row of a folder.
fn found_entry(video: Value) -> Value {
    let mut entry = json!({
        "id": video["id"].clone(),
        "title": video["title"].clone(),
        "year": video["year"].clone(),
        "folder": false,
        "artwork": video["artwork"].clone(),
    });
    if let Some(label) = episode_label(&video) {
        entry["episodeLabel"] = label.into();
    }
    entry["video"] = video;
    entry
}

/// How a Library entry plays, or opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EntryAction {
    /// A folder, series, season, album, playlist or box set.
    Open,
    /// A film or episode: Direct Play in the Video lane.
    Video(String),
    /// A song under a music library album: Direct Play in the Music lane.
    Song,
    /// A photo in a Jellyfin folder/photo library: opens in the built-in photo viewer.
    Photo,
    /// Nothing this client can play (books, unsupported rows).
    None,
}

/// The video ids of a folder in the order on screen, for the queue that `id` opens in. A film
/// chosen at the top of a library opens alone: that is the whole collection, not a folder.
fn folder_queue(entries: &[Value], id: &str, inside: bool, sort: LibrarySort) -> Vec<String> {
    let kind = |entry: &Value| {
        let kind = entry["kind"]
            .as_str()
            .or_else(|| entry["video"]["kind"].as_str());
        kind.unwrap_or("Movie").to_owned()
    };
    let videos: Vec<_> = arrange_entries(entries, "", sort)
        .into_iter()
        .filter_map(|entry| match entry_action(&entry, false) {
            EntryAction::Video(id) if inside || kind(&entry) != "Movie" => Some(id),
            _ => None,
        })
        .collect();
    let Some(at) = videos.iter().position(|video| video == id) else {
        return Vec::new();
    };
    // The core takes no more than this at once.
    let first = at.saturating_sub(FOLDER_QUEUE / 2);
    videos.into_iter().skip(first).take(FOLDER_QUEUE).collect()
}

/// The streams of the folder that a film was opened from, and which one is the film.
fn queue_of_folder(reply: &Value) -> Option<(Vec<&str>, usize)> {
    let streams: Vec<_> = reply["playlistStreams"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let index = usize::try_from(reply["playlistIndex"].as_u64()?).ok()?;
    (index < streams.len()).then_some((streams, index))
}

pub(crate) fn entry_action(entry: &Value, in_music_album: bool) -> EntryAction {
    if entry["folder"] == true {
        return EntryAction::Open;
    }
    if let Some(id) = entry["video"]["id"].as_str() {
        return EntryAction::Video(id.to_owned());
    }
    if in_music_album && entry["kind"] == "Audio" {
        return EntryAction::Song;
    }
    if entry["kind"] == "Photo" {
        return EntryAction::Photo;
    }
    EntryAction::None
}

fn is_music_collection(node: &Value) -> bool {
    node["collection"]
        .as_str()
        .is_some_and(|c| c.eq_ignore_ascii_case("music"))
}

pub(crate) fn overview_request(action: &str) -> Value {
    json!({"action": action, "browse": true})
}

#[derive(serde::Deserialize, serde::Serialize)]
struct SavedSession {
    server: String,
    credential: String,
}

fn saved_session_path() -> PathBuf {
    if cfg!(test) {
        // A test that signs out must not forget the sign-in of whoever runs it.
        let name = format!("okp-test-{}-jellyfin-session.json", std::process::id());
        return env::temp_dir().join(name);
    }
    if let Some(config_home) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(config_home).join("ok-player/jellyfin-session.json");
    }
    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".config/ok-player/jellyfin-session.json");
    }
    PathBuf::from("ok-player-jellyfin-session.json")
}

fn load_saved_session() -> Option<SavedSession> {
    let bytes = fs::read(saved_session_path()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The credential is a revocable device grant, never the password. The file is private
/// to the user (0600) and written atomically.
fn store_saved_session(session: &SavedSession) -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = saved_session_path();
    let Some(dir) = path.parent() else {
        return false;
    };
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let Ok(bytes) = serde_json::to_vec(session) else {
        return false;
    };
    let staging = path.with_extension("json.tmp");
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&staging)
        .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()));
    written.is_ok() && fs::rename(&staging, &path).is_ok()
}

fn forget_saved_session() {
    let _ = fs::remove_file(saved_session_path());
}

/// A video of the library that the viewer opens.
struct ChosenVideo {
    id: String,
    version: Option<String>,
    /// The videos it is queued with, itself among them. Empty when it opens alone.
    folder: Vec<String>,
}

/// The rows of a folder are right for no number: it could not be read again.
const UNKNOWN: u64 = u64::MAX;
/// A list that failed is asked for again after so long.
const ASK_AGAIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
static NEXT_OPENING: AtomicU64 = AtomicU64::new(0);

/// One step of the folder path. The first step is the library root.
#[derive(Clone, Debug)]
struct Folder {
    root: String,
    id: String,
    title: String,
    music: bool,
    entries: Vec<Value>,
    next: Option<u64>,
    /// The server ignores a search here. Filter all pages on this device.
    filter_locally: bool,
    /// A page waiting for member checks does not own the next-page cursor.
    partial: std::collections::BTreeMap<u64, String>,
    reload_folder: bool,
    /// The page at `next` is on its way.
    loading: bool,
    /// The text of the filter here, kept while a folder inside covers this page. That of the page
    /// on screen is `Model::filter`.
    filter: String,
    /// The number of the news that these rows are right for, when the client follows them.
    since: Option<u64>,
    /// Which opening of a folder this is. What was asked for an earlier one does not fit.
    opened: u64,
    /// Something changed while it was read, so it is read once more.
    stale: bool,
}

/// The rows on screen. With an active local filter a later page can insert matches between them when
/// the viewer chose a sort order, and new titles of the server come between them too.
struct FilteredPage {
    folder: String,
    list: bool,
    rows: Vec<Value>,
}

impl FilteredPage {
    fn extended_by(&self, rows: &[Value]) -> bool {
        let mut rest = rows.iter();
        self.rows.iter().all(|old| rest.any(|new| new == old))
    }
}

/// How a collection is laid out: posters in a grid, or 56 px rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryView {
    Grid,
    List,
}

/// Whether an entry has a poster the server can send.
fn entry_has_artwork(entry: &Value) -> bool {
    entry_cover(entry).is_some()
}

/// The item whose picture an entry shows, when the server has one: an episode on the overview
/// page names the series here.
fn entry_cover(entry: &Value) -> Option<&str> {
    entry["cover"].as_str().or_else(|| {
        entry["id"]
            .as_str()
            .filter(|_| entry["artwork"] == true || entry["video"]["artwork"] == true)
    })
}

/// A video without a picture on the server: the player makes one from a frame of it.
fn entry_without_picture(entry: &Value) -> Option<&str> {
    let video = &entry["video"];
    let may = entry["folder"] != true
        && entry["posterHidden"] != true
        && video["posterHidden"] != true
        && entry_cover(entry).is_none();
    video["id"].as_str().filter(|_| may)
}

/// Whose picture an entry shows, sooner or later.
fn entry_picture(entry: &Value) -> Option<&str> {
    entry_cover(entry).or_else(|| entry_without_picture(entry))
}

/// "S1 E3" for an episode.
fn episode_label(video: &Value) -> Option<String> {
    (video["kind"] == "Episode").then(|| {
        match (video["season"].as_u64(), video["episode"].as_u64()) {
            (Some(season), Some(episode)) => format!("S{season} E{episode}"),
            _ => "Episode".to_owned(),
        }
    })
}

/// The view a collection opens in. A choice the user made for it wins; otherwise a
/// collection where more than half of what has loaded has no poster is a list, because a
/// grid of empty tiles shows nothing to choose between (GNOME HIG, grid views).
pub(crate) fn library_view_for(entries: &[Value], chosen: Option<LibraryView>) -> LibraryView {
    if let Some(view) = chosen {
        return view;
    }
    let artless = entries
        .iter()
        .filter(|entry| !entry_has_artwork(entry))
        .count();
    if artless * 2 > entries.len() {
        LibraryView::List
    } else {
        LibraryView::Grid
    }
}

/// "2 h 29 min", "48 min": a runtime for a row's metadata line.
pub(crate) fn library_runtime(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds < 60.0 {
        return None;
    }
    let minutes = (seconds / 60.0).round() as u64;
    Some(match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    })
}

/// "1968 · 2 h 29 min", either part left out when the server does not know it.
pub(crate) fn library_row_meta(entry: &Value) -> String {
    let runtime = entry["video"]["duration"]
        .as_f64()
        .or_else(|| entry["duration"].as_f64())
        .and_then(library_runtime);
    let made = entry["episodeLabel"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| entry_year(entry).map(|year| year.to_string()));
    [made, runtime]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// "Folder · 17 videos": what a place to open is, and how much is inside when the server
/// says so. The bare word alone does not tell what the folder is for.
fn folder_caption(entry: &Value) -> String {
    let kind = entry["kind"].as_str().unwrap_or("Folder");
    let Some(count) = entry["itemCount"].as_u64() else {
        return kind.to_owned();
    };
    let noun = match (entry["videosOnly"] == true, count) {
        (_, 0) => return format!("{kind} · Empty"),
        (true, 1) => "video",
        (true, _) => "videos",
        (false, 1) => "item",
        (false, _) => "items",
    };
    format!("{kind} · {count} {noun}")
}

/// The fraction watched, when it is worth a progress bar.
fn entry_progress(entry: &Value) -> Option<f64> {
    let pos = entry["video"]["position"]
        .as_f64()
        .or_else(|| entry["position"].as_f64())?;
    let dur = entry["video"]["duration"]
        .as_f64()
        .or_else(|| entry["duration"].as_f64())?;
    if dur <= 0.0 || pos <= 1.0 {
        return None;
    }
    let frac = pos / dur;
    (0.01..0.96).contains(&frac).then_some(frac)
}

/// What the client said about the films to continue and to pick from.
#[derive(Default)]
struct Shelves {
    /// The films and episodes to continue, the latest first.
    continuing: Vec<Value>,
    recent: Vec<Value>,
    /// The films that were added last, the newest first, for Home.
    films: Vec<Value>,
    /// The episodes that follow one that was finished.
    next: Vec<Value>,
    /// What came to each library in the last weeks.
    fresh: Vec<Value>,
    /// The client said what is fresh, also when that is nothing.
    fresh_read: bool,
}

/// Which request a shelf reply answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShelfReply {
    Resume,
    History,
    Recent,
    Fresh,
}

impl ShelfReply {
    fn request(self) -> Value {
        match self {
            Self::Resume => overview_request("resume"),
            Self::Fresh => json!({"action":"fresh"}),
            // What the server knows and the places kept on this computer.
            Self::History => json!({"action":"history"}),
            Self::Recent => {
                let mut request = overview_request("recent");
                request["films"] = true.into();
                request
            }
        }
    }
}

impl Shelves {
    fn take_reply(&mut self, reply: &Value) {
        if let Some(fresh) = reply["fresh"].as_array() {
            self.fresh = fresh.clone();
            self.fresh_read = true;
            return;
        }
        // The core lays both shelves out again with every reply, from all it has read so far.
        let home = &reply["home"];
        let rows = |shelf: &str| home[shelf].as_array().cloned().unwrap_or_default();
        self.continuing = rows("continuing");
        self.recent = rows("recent");
        self.films = rows("films");
        self.next = rows("next");
    }

    /// The edition in which this film has its place, when that was kept on this computer.
    fn edition(&self, id: &str) -> Option<&str> {
        self.continuing.iter().find(|row| row["id"] == id)?["edition"].as_str()
    }

    /// Home's rails: what to continue, the latest films, then the latest episodes.
    fn home(&self, private: bool) -> Vec<HomeMovieItem> {
        let continuing: &[Value] = if private { &[] } else { &self.continuing };
        let continuing = continuing.iter().filter_map(|row| home_item(row, true));
        let films = self.films.iter().filter_map(|row| home_item(row, false));
        let episodes = self
            .recent
            .iter()
            .filter(|row| row["kind"] != "Movie")
            .filter_map(|row| {
                let mut item = home_item(row, false)?;
                item.recent_kind = Some(if row["kind"] == "Video" {
                    HomeRecentKind::Video
                } else {
                    HomeRecentKind::Episode
                });
                Some(item)
            });
        continuing
            .take(HOME_MOVIE_LIMIT)
            .chain(films.take(HOME_MOVIE_LIMIT))
            .chain(episodes)
            .collect()
    }
}

/// A shelf row, or a folder entry with its `video`, as Home shows it.
fn home_item(entry: &Value, continues: bool) -> Option<HomeMovieItem> {
    let video = Some(&entry["video"])
        .filter(|video| video.is_object())
        .unwrap_or(entry);
    let of = |key: &str| {
        [&video[key], &entry[key]]
            .into_iter()
            .find(|v| !v.is_null())
    };
    let title = of("title").or_else(|| of("name")).and_then(Value::as_str);
    let series = video["series"].as_str().filter(|name| !name.is_empty());
    let episode = episode_label(video);
    let id = of("id")?.as_str()?.to_owned();
    let still = video["artwork"] == true || entry["artwork"] == true;
    Some(HomeMovieItem {
        cover: video["seriesPoster"]["id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| still.then(|| id.clone())),
        id,
        title: series
            .filter(|_| episode.is_some())
            .or(title)
            .unwrap_or("Movie")
            .to_owned(),
        year: of("year").and_then(Value::as_u64),
        episode,
        duration: of("duration").and_then(Value::as_f64),
        position: of("position").and_then(Value::as_f64).filter(|_| continues),
        backdrop: video["backdrop"] == true || entry["backdrop"] == true,
        continues,
        recent_kind: None,
    })
}

#[derive(Default)]
struct Model {
    user: Option<String>,
    roots: Vec<Value>,
    path: Vec<Folder>,
    shelves: Shelves,
    /// The overview page, and all of its rows in one list.
    overview_shelves: Vec<okp_core::library_shelves::LibraryShelf>,
    overview: Vec<Value>,
    /// Libraries as they were when the viewer left them, or read before they were opened.
    kept: HashMap<String, Folder>,
    home_movies: Vec<HomeMovieItem>,
    music_albums: Vec<RemoteMusicAlbum>,
    textures: HashMap<String, gdk::Texture>,
    requested_art: HashSet<String>,
    artwork_queue: std::collections::VecDeque<String>,
    fetching_art: bool,
    /// Videos that wait for a frame of their own. One is made at a time.
    still_queue: std::collections::VecDeque<String>,
    making_still: bool,
    /// Of this title, and whether it has a picture of its own by now.
    still_of: (String, bool),
    sort: LibrarySort,
    filter: String,
    found: Option<Found>,
    /// The set of hidden folders that the client told of last.
    hidden_set: u64,
    folder_status: Option<&'static str>,
    busy: bool,
    /// Grid or List as the user chose it, per collection or folder, for this session.
    chosen_views: HashMap<String, LibraryView>,
}

/// What the server found for the filter inside the page on screen.
struct Found {
    /// The open folder, empty on the overview page, and the words looked for.
    page: String,
    query: String,
    turn: u64,
    rows: Vec<Value>,
    searching: bool,
    error: Option<String>,
}

impl Found {
    fn ids(&self) -> HashSet<String> {
        let ids = self.rows.iter().filter_map(|row| row["id"].as_str());
        ids.map(str::to_owned).collect()
    }
}

/// The viewer is still typing until this long after the text changed last.
const SEARCH_PAUSE: Duration = Duration::from_millis(300);
const LOADING_FOLDERS: &str = "Loading Jellyfin folders…";
const RETRY_FOLDERS: &str =
    "Jellyfin could not list the folders. Only individually checked titles are shown.";
const SEARCHING: &str = "Searching…";
const NO_MATCH: &str = "Nothing here matches the filter.";

impl Model {
    /// Nothing of the library is listed any more. Covers that were asked for may never come: the
    /// client gives them only for what it has listed since.
    fn forget_lists(&mut self) {
        self.shelves = Shelves::default();
        self.overview.clear();
        self.overview_shelves.clear();
        self.kept.clear();
        self.home_movies.clear();
        self.music_albums.clear();
        self.requested_art.clear();
        self.artwork_queue.clear();
        self.still_queue.clear();
        self.found = None;
        self.hidden_set = 0;
        self.folder_status = None;
    }

    /// Another search follows, or none. The client forgets what the last one listed, so the covers
    /// that it still waits for would never come. They are asked for when something lists them again.
    fn drop_found(&mut self) -> Option<Found> {
        let found = self.found.take()?;
        self.forget_covers(found.ids());
        Some(found)
    }

    /// These titles were listed. A picture that did not come for one that nothing lists any more is
    /// asked for again when the title is back.
    fn forget_covers(&mut self, listed_before: HashSet<String>) {
        let listed = self.listed();
        let textures = &self.textures;
        let gone: HashSet<_> = listed_before
            .into_iter()
            .filter(|id| !listed.contains(id))
            .flat_map(|id| [backdrop_key(&id), id])
            .filter(|key| !textures.contains_key(key))
            .collect();
        self.artwork_queue.retain(|id| !gone.contains(id));
        self.still_queue.retain(|id| !gone.contains(id));
        self.requested_art.retain(|id| !gone.contains(id));
    }

    /// The pictures of the titles that are listed, as the server names them.
    fn covers(&self) -> HashMap<String, HashSet<String>> {
        let shelves = [
            &self.shelves.continuing,
            &self.shelves.recent,
            &self.shelves.films,
            &self.shelves.next,
            &self.shelves.fresh,
        ];
        let folders = self.path.iter().chain(self.kept.values());
        let folders = folders.map(|folder| &folder.entries);
        let mut covers: HashMap<_, HashSet<_>> = HashMap::new();
        for row in shelves.into_iter().chain(folders).flatten() {
            // A film in a folder names its picture one step deeper than one on a shelf.
            let inner = &row["video"]["artworkTag"];
            let own = if inner.is_string() {
                inner
            } else {
                &row["artworkTag"]
            };
            let series = &row["seriesPoster"];
            for (title, tag) in [(row, own), (series, &series["artworkTag"])] {
                if let Some(id) = title["id"].as_str() {
                    let tag = tag.as_str().unwrap_or_default();
                    covers
                        .entry(id.to_owned())
                        .or_default()
                        .insert(tag.to_owned());
                }
            }
        }
        covers
    }

    /// A title that was listed has another picture now, or its first one: it takes the place of the
    /// old one, or of a frame that was made meanwhile. Gives what is to be asked for.
    fn renew_covers(&mut self, before: &HashMap<String, HashSet<String>>) -> Vec<String> {
        let is_new = |(id, tags): &(String, HashSet<String>)| {
            let named = |tags: &HashSet<String>| tags.iter().any(|tag| !tag.is_empty());
            before.get(id).is_some_and(|known| {
                // Another picture, or none any more in one of the lists. The first lists that name none
                // say nothing new.
                !tags.is_subset(known) || named(known) && !named(tags)
            })
        };
        let renewed: Vec<_> = self
            .covers()
            .into_iter()
            .filter(is_new)
            .map(|(id, _)| id)
            .collect();
        for id in &renewed {
            self.still_of.1 |= self.still_of.0 == *id;
            self.textures.remove(id);
            self.requested_art.remove(id);
        }
        self.artwork_queue.retain(|id| !renewed.contains(id));
        self.still_queue.retain(|id| !renewed.contains(id));
        renewed
    }

    fn filtering_pages(&self) -> bool {
        !self.filter.trim().is_empty()
            && self.path.last().is_some_and(|folder| {
                folder.filter_locally && folder.next.is_some_and(|next| next > 0)
            })
    }

    fn searches(&self, turn: u64) -> bool {
        self.found.as_ref().is_some_and(|found| found.turn == turn)
    }

    /// The search that belongs to the filter and the page on screen, when there is something to
    /// look for. A folder that has not been listed yet cannot be searched, nor can music.
    fn wanted_search(&self) -> Option<(String, String, Value)> {
        let query = self.filter.trim();
        if query.chars().count() < 2 {
            return None;
        }
        let (page, mut request) = match self.path.last() {
            Some(folder) if folder.music || folder.filter_locally || folder.next == Some(0) => {
                return None;
            }
            Some(folder) => (
                folder.id.clone(),
                json!({"action":"find","root":folder.root,"parent":folder.id}),
            ),
            None if self.overview.is_empty() && self.folder_status != Some(RETRY_FOLDERS) => {
                return None;
            }
            None => (String::new(), overview_request("search")),
        };
        request["query"] = query.into();
        Some((page, query.to_owned(), request))
    }

    /// Everything that some page lists now.
    fn listed(&self) -> HashSet<String> {
        let shelves = [
            &self.shelves.continuing,
            &self.shelves.recent,
            &self.shelves.films,
            &self.shelves.next,
            &self.shelves.fresh,
        ];
        let folders = self.path.iter().chain(self.kept.values());
        let folders = folders.map(|folder| &folder.entries);
        let found = self.found.iter().map(|found| &found.rows);
        let rows = shelves.into_iter().chain(folders).chain(found).flatten();
        let rows = rows
            .flat_map(|row| [&row["id"], &row["seriesPoster"]["id"]])
            .filter_map(Value::as_str);
        let albums = self.music_albums.iter().map(|album| album.id.as_str());
        rows.chain(albums).map(str::to_owned).collect()
    }
}

/// An album was asked for, and then "Show adult content" was turned off or a library was marked.
const CHOOSE_ALBUM_AGAIN: &str = "Adult content is hidden now. Choose the album again.";

/// The same for a film that was on its way back from under a song.
const CHOOSE_FILM_AGAIN: &str = "Adult content is hidden now. Choose the video again.";

/// Where a film starts.
#[derive(Clone, Copy)]
pub(crate) enum VideoStart {
    /// Where it was left. The core's own place wins over the listed one.
    Resume(f64),
    Beginning,
    /// At a chapter the viewer clicked.
    Chapter(f64),
}

/// A play that a phone asked for: it can be called off before the server
/// answers, and the phone hears why nothing opened.
pub(crate) struct PhonePlay {
    wanted: Box<dyn Fn() -> bool>,
    failed: Box<dyn Fn(&str)>,
    settled: Cell<bool>,
}

impl PhonePlay {
    pub(crate) fn new(
        wanted: impl Fn() -> bool + 'static,
        failed: impl Fn(&str) + 'static,
    ) -> Self {
        Self {
            wanted: Box::new(wanted),
            failed: Box::new(failed),
            settled: Cell::new(false),
        }
    }

    fn fail(&self, message: &str) {
        if !self.settled.replace(true) {
            (self.failed)(message);
        }
    }
}

/// An expired sign-in or a new account drops the reply unheard.
impl Drop for PhonePlay {
    fn drop(&mut self) {
        self.fail("Sign in to Jellyfin on the player.");
    }
}

#[derive(Clone)]
struct PlayingVideo {
    stream: String,
    id: String,
    /// The edition that plays, when it is known.
    version: Option<String>,
    credit: Option<String>,
    /// Chosen in a private session.
    private: bool,
}

/// A film a song parked, on its way back.
struct Returning {
    stream: String,
    choice: Choice,
}

/// Who a film or episode belongs to: "Series · S1 E3", or a film's year.
fn video_credit(video: &Value) -> Option<String> {
    let Some(series) = video["series"].as_str().filter(|name| !name.is_empty()) else {
        return video["year"].as_u64().map(|year| year.to_string());
    };
    Some(
        match (video["season"].as_u64(), video["episode"].as_u64()) {
            (Some(season), Some(episode)) => format!("{series} · S{season} E{episode}"),
            _ => series.to_owned(),
        },
    )
}

pub(crate) struct LibrarySurface {
    pub(crate) page: gtk::Box,
    state: Rc<RefCell<PlayerState>>,
    client: RefCell<Arc<Mutex<Jellyfin>>>,
    content: gtk::Stack,
    notice: gtk::Label,
    server_entry: gtk::Entry,
    user_entry: gtk::Entry,
    password_entry: gtk::PasswordEntry,
    keep_signed_in: gtk::CheckButton,
    sign_in_button: gtk::Button,
    quick_connect_button: gtk::Button,
    quick_connect_code: gtk::Label,
    /// "4 albums in Music": what this computer holds, on the not-connected page.
    local_title: gtk::Label,
    /// "4 albums in Music" again, on the connected page's "This computer".
    computer_title: gtk::Label,
    /// The connected browser: one toolbar on the page gutter above the grid.
    toolbar: LibraryToolbar,
    browse_stack: gtk::Stack,
    /// The chosen title beside the shelves, or in their place in a small window.
    panel: gtk::ScrolledWindow,
    details_box: gtk::Box,
    scroller: gtk::ScrolledWindow,
    shelves_box: gtk::Box,
    pages: Pages,
    narrow: Cell<bool>,
    /// "This computer" is the page shown instead of a collection.
    showing_computer: Cell<bool>,
    on_open_music: RefCell<Option<Rc<dyn Fn()>>>,
    on_open_file: RefCell<Option<Rc<dyn Fn()>>>,
    more_button: gtk::Button,
    retry_pages: gtk::Box,
    grid: gtk::FlowBox,
    filtered_page: RefCell<Option<FilteredPage>>,
    live: live::Live,
    sleep: RefCell<Option<gtk::gio::SignalSubscription>>,
    status: gtk::Label,
    model: RefCell<Model>,
    /// A video plays: the disk, the network and the decoder are its own, so no frames are made.
    stills_wait: Arc<std::sync::atomic::AtomicBool>,
    /// The film or episode this library opened last, for the desktop's media controls.
    playing: RefCell<Option<PlayingVideo>>,
    returning: RefCell<Option<Returning>>,
    /// The signed-in account as the core names it, opaque; none in a private session.
    account: RefCell<Option<String>>,
    /// Whose rows of the last start's queue may open, as the core names it.
    playlist_profile: RefCell<Option<String>>,
    /// The ones this sign-in had before: the content policy changes it.
    earlier_profiles: RefCell<Vec<String>>,
    /// The policy in force was asked for in a private session, which has no profile.
    private_policy: Cell<bool>,
    /// The last policy was sent and has not been answered, or did not get through, so the client
    /// opens nothing. Retry and opening the library send it again.
    policy_owed: Cell<bool>,
    /// The newest titles did not come. They are asked for again.
    recent_owed: Cell<bool>,
    /// The server closed these libraries. It names their newest titles again when they are open.
    closed_libraries: RefCell<HashSet<String>>,
    /// It was sent, and its answer is on its way. Whether it is that of a private session.
    policy_sent: Cell<Option<bool>>,
    /// How often adult content was hidden: the switch was turned off, or a library marked. What
    /// was asked for before that is answered under a policy that is over.
    hidings: Cell<u64>,
    search_turn: Cell<u64>,
    /// The filter gets the text of the page that comes, and not from the viewer.
    turning_page: Cell<bool>,
    /// The libraries that the server lists without adult content.
    plain_roots: RefCell<HashSet<String>>,
    /// The photos that are open, each in a window of its own.
    photo_windows: RefCell<Vec<glib::WeakRef<gtk::Window>>>,
    /// How many films and albums were asked for to play and not answered yet.
    plays_asked: Cell<u32>,
    /// The page and Play share one cursor per policy, library and album.
    album_reads: RefCell<HashMap<AlbumRead, Vec<TracksReady>>>,
    incoming: RefCell<Option<IncomingQueue>>,
    /// When the policy failed that brings the albums of the Music page. It is asked for again.
    albums_failed: Cell<Option<Instant>>,
    /// Libraries whose albums did not all come. They are read again when the viewer
    /// opens the Music page or the Library.
    albums_left: RefCell<Vec<String>>,
    /// The library whose films Home offers, and whether they are to be read again.
    /// Why the last policy did not get through. Until one does the client refuses everything.
    policy_error: RefCell<Option<String>>,
    /// When the last one did not get through.
    policy_failed: Cell<Option<Instant>>,
    /// Bumps with every policy that is sent: the answer to an earlier one is void.
    policy_turn: Cell<u64>,
    /// The `policy_turn` whose places were asked for: see [`Self::keep_places_again`].
    places_asked: Cell<Option<u64>>,
    /// The client signed in and then got no policy: it takes no other sign-in.
    unusable_client: Cell<bool>,
    /// The waiting title the viewer chose while signed out.
    chosen_title: RefCell<Option<crate::queue_resume::Chosen>>,
    /// Bumps when the queue is asked for again: an answer to an earlier request is void.
    resume_turn: Cell<u64>,
    /// The account whose sign-in expired while its film was parked.
    parked_account: RefCell<Option<String>>,
    /// Changes when shelf replies on their way are void.
    shelf_turn: Cell<u64>,
    /// Whether the shelves on screen are those of a private session.
    shelves_private: Cell<bool>,
    /// Bumps on every sign-in, sign-out and navigation; stale replies are dropped.
    epoch: Cell<u64>,
    restored: Cell<bool>,
    silent_restoring: Cell<bool>,
    show_adult: Cell<bool>,
    pending_collection: RefCell<Option<String>>,
    on_played: RefCell<Option<PlayedHandler>>,
    on_home_movies: RefCell<Option<HomeMoviesHandler>>,
    on_music_albums: RefCell<Option<MusicAlbumsHandler>>,
    status_toast: RefCell<Option<Rc<crate::StatusToast>>>,
    /// Every request to the client, in the order it was made.
    queue: Rc<RequestQueue>,
    /// The place in the film or episode that plays (#1584).
    viewing: Rc<Viewing>,
    /// The core keeps places for the signed-in account.
    viewing_writable: Cell<bool>,
    /// The folder of the history, where the core keeps them. None keeps nothing.
    viewing_directory: RefCell<Option<PathBuf>>,
    me: RefCell<Weak<LibrarySurface>>,
}

impl LibrarySurface {
    pub(crate) fn new(state: Rc<RefCell<PlayerState>>) -> Rc<Self> {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.add_css_class("okp-library-page");
        page.set_hexpand(true);
        page.set_vexpand(true);

        let notice = gtk::Label::new(None);
        notice.add_css_class("okp-library-notice");
        notice.set_wrap(true);
        notice.set_xalign(0.0);
        notice.set_visible(false);
        page.append(&notice);

        let content = gtk::Stack::new();
        content.set_hhomogeneous(false);
        content.set_vhomogeneous(false);
        content.set_hexpand(true);
        content.set_vexpand(true);
        page.append(&content);

        // Not connected: the two sources, named. What is on this computer is already
        // playable; Jellyfin says it is not connected and holds the form that connects it.
        let (local, local_title, open_music_button, open_file_button) = local_source_card();
        local.set_width_request(SOURCE_CARD_WIDTH);

        let sign_in = gtk::Box::new(gtk::Orientation::Vertical, 10);
        sign_in.add_css_class("okp-library-source");
        sign_in.set_valign(gtk::Align::Start);
        sign_in.set_width_request(SOURCE_CARD_WIDTH);
        let eyebrow = gtk::Label::new(Some("Jellyfin  ·  not connected"));
        eyebrow.add_css_class("okp-library-source-eyebrow");
        eyebrow.set_xalign(0.0);
        sign_in.append(&eyebrow);
        let title = gtk::Label::new(Some("Connect your server"));
        title.add_css_class("okp-library-source-title");
        title.set_xalign(0.0);
        sign_in.append(&title);
        let intro = gtk::Label::new(Some(
            "Browse your libraries and Direct Play the original files.",
        ));
        intro.add_css_class("okp-library-source-detail");
        intro.set_xalign(0.0);
        intro.set_wrap(true);
        intro.set_max_width_chars(36);
        sign_in.append(&intro);
        let server_entry = gtk::Entry::new();
        server_entry.set_placeholder_text(Some("Server address (https://…)"));
        server_entry.add_css_class("okp-library-input");
        sign_in.append(&server_entry);
        let user_entry = gtk::Entry::new();
        user_entry.set_placeholder_text(Some("Username"));
        user_entry.add_css_class("okp-library-input");
        sign_in.append(&user_entry);
        let password_entry = gtk::PasswordEntry::new();
        password_entry.set_property("placeholder-text", "Password");
        password_entry.set_show_peek_icon(true);
        password_entry.add_css_class("okp-library-input");
        sign_in.append(&password_entry);
        let keep_signed_in = gtk::CheckButton::with_label("Keep me signed in");
        keep_signed_in.add_css_class("okp-library-checkbox");
        keep_signed_in.set_active(true);
        sign_in.append(&keep_signed_in);
        let sign_in_button = gtk::Button::with_label("Sign In");
        sign_in_button.add_css_class("okp-library-primary-btn");
        sign_in_button.set_has_frame(false);
        sign_in.append(&sign_in_button);
        let quick_connect_button = gtk::Button::with_label("Use Quick Connect");
        quick_connect_button.add_css_class("okp-library-secondary-btn");
        quick_connect_button.set_has_frame(false);
        sign_in.append(&quick_connect_button);
        let quick_connect_code = gtk::Label::new(None);
        quick_connect_code.add_css_class("okp-library-quick-code");
        quick_connect_code.set_selectable(true);
        quick_connect_code.set_wrap(true);
        quick_connect_code.set_visible(false);
        sign_in.append(&quick_connect_code);

        // Side by side while both fit, one under the other in a narrow window.
        let sources = crate::wrap_row::WrapRow::new(
            "okp-library-sources",
            20,
            16,
            &[local.upcast_ref(), sign_in.upcast_ref()],
        );
        sources.set_valign(gtk::Align::Start);
        let sources_scroller = gtk::ScrolledWindow::new();
        sources_scroller.add_css_class("okp-music-scroller");
        sources_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        sources_scroller.set_hexpand(true);
        sources_scroller.set_vexpand(true);
        sources_scroller.set_child(Some(&sources));
        content.add_named(&sources_scroller, Some("signin"));

        // Connected: the libraries on the left, always in sight and one press away at any width;
        // beside them the toolbar, the shelves under it, and the chosen title on the right.
        let browser = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        browser.add_css_class("okp-library-browser");
        browser.set_hexpand(true);
        browser.set_vexpand(true);
        let toolbar = LibraryToolbar::new();
        browser.append(&toolbar.side);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.set_hexpand(true);
        column.set_vexpand(true);
        column.append(&toolbar.row);
        browser.append(&column);
        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        main.add_css_class("okp-library-main");
        main.set_hexpand(true);
        main.set_vexpand(true);
        let status = gtk::Label::new(None);
        status.add_css_class("okp-music-empty-text");
        status.add_css_class("okp-library-status");
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_visible(false);
        main.append(&status);
        let grid = gtk::FlowBox::new();
        grid.add_css_class("okp-library-grid");
        grid.set_selection_mode(gtk::SelectionMode::None);
        grid.set_homogeneous(false);
        grid.set_hexpand(true);
        grid.set_valign(gtk::Align::Start);
        grid.set_min_children_per_line(1);
        grid.set_max_children_per_line(12);
        grid.set_column_spacing(GRID_COLUMN_SPACING);
        grid.set_row_spacing(18);
        let grid_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let shelves_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shelves_box.add_css_class("okp-library-shelves");
        shelves_box.set_visible(false);
        grid_box.append(&shelves_box);
        grid_box.append(&grid);
        let retry_pages = gtk::Box::new(gtk::Orientation::Vertical, 6);
        retry_pages.set_halign(gtk::Align::Center);
        retry_pages.set_visible(false);
        grid_box.append(&retry_pages);
        let more_button = gtk::Button::with_label("Load more");
        more_button.add_css_class("okp-library-secondary-btn");
        more_button.set_has_frame(false);
        more_button.set_halign(gtk::Align::Center);
        more_button.set_margin_bottom(24);
        more_button.set_visible(false);
        grid_box.append(&more_button);
        let scroller = gtk::ScrolledWindow::new();
        scroller.add_css_class("okp-music-scroller");
        scroller.set_hexpand(true);
        scroller.set_vexpand(true);
        scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroller.set_child(Some(&grid_box));
        main.append(&scroller);
        // "This computer" while connected: the same card the not-connected page shows.
        let (computer_card, computer_title, computer_music, computer_file) = local_source_card();
        computer_card.set_halign(gtk::Align::Start);
        let computer_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        computer_page.add_css_class("okp-library-computer");
        computer_page.append(&computer_card);
        let details_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        details_box.add_css_class("okp-library-details");
        let details_scroller = gtk::ScrolledWindow::new();
        details_scroller.add_css_class("okp-music-scroller");
        details_scroller.add_css_class("okp-library-panel");
        details_scroller.set_vexpand(true);
        details_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        details_scroller.set_child(Some(&details_box));
        details_scroller.set_visible(false);

        let browse_stack = gtk::Stack::new();
        browse_stack.set_hhomogeneous(false);
        browse_stack.set_vhomogeneous(false);
        browse_stack.set_hexpand(true);
        browse_stack.set_vexpand(true);
        browse_stack.add_named(&main, Some("grid"));
        browse_stack.add_named(&computer_page, Some("computer"));
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.set_vexpand(true);
        body.append(&browse_stack);
        body.append(&details_scroller);
        column.append(&body);
        // It has the width of the page whatever is shown, and tells when that changes.
        let ruler = gtk::DrawingArea::new();
        ruler.set_hexpand(true);
        ruler.set_can_target(false);
        page.append(&ruler);
        content.add_named(&browser, Some("browse"));

        // Reconnecting a saved sign-in: a spinner instead of an empty sign-in form.
        let connecting = gtk::Box::new(gtk::Orientation::Vertical, 12);
        connecting.add_css_class("okp-library-connecting");
        connecting.set_halign(gtk::Align::Center);
        connecting.set_valign(gtk::Align::Center);
        let connecting_spinner = gtk::Spinner::new();
        connecting_spinner.set_size_request(28, 28);
        connecting_spinner.set_spinning(true);
        connecting.append(&connecting_spinner);
        let connecting_label = gtk::Label::new(Some("Connecting to Jellyfin…"));
        connecting_label.add_css_class("okp-music-empty-text");
        connecting.append(&connecting_label);
        content.add_named(&connecting, Some("connecting"));
        content.set_visible_child_name("signin");

        let queue = Rc::new(RequestQueue::default());
        let surface = Rc::new(Self {
            page,
            state,
            client: Default::default(),
            content,
            notice,
            server_entry,
            user_entry,
            password_entry,
            keep_signed_in,
            sign_in_button,
            quick_connect_button,
            quick_connect_code,
            local_title,
            computer_title,
            toolbar,
            browse_stack,
            panel: details_scroller,
            details_box,
            scroller,
            shelves_box,
            pages: Pages::default(),
            narrow: Cell::new(false),
            showing_computer: Cell::new(false),
            on_open_music: RefCell::new(None),
            on_open_file: RefCell::new(None),
            more_button,
            retry_pages,
            grid,
            filtered_page: RefCell::default(),
            live: live::Live::default(),
            sleep: RefCell::default(),
            status,
            model: RefCell::new(Model::default()),
            stills_wait: Arc::default(),
            playing: RefCell::new(None),
            returning: RefCell::new(None),
            account: RefCell::new(None),
            playlist_profile: RefCell::new(None),
            earlier_profiles: RefCell::default(),
            private_policy: Cell::new(false),
            policy_owed: Cell::new(false),
            recent_owed: Cell::new(false),
            closed_libraries: RefCell::default(),
            policy_sent: Cell::new(None),
            hidings: Cell::new(0),
            search_turn: Cell::new(0),
            turning_page: Cell::new(false),
            plain_roots: RefCell::default(),
            photo_windows: RefCell::default(),
            plays_asked: Cell::new(0),
            album_reads: RefCell::default(),
            incoming: RefCell::default(),
            albums_failed: Cell::new(None),
            albums_left: RefCell::default(),
            policy_error: RefCell::default(),
            policy_failed: Cell::new(None),
            policy_turn: Cell::new(0),
            places_asked: Cell::new(None),
            unusable_client: Cell::new(false),
            chosen_title: RefCell::new(None),
            resume_turn: Cell::new(0),
            parked_account: RefCell::new(None),
            shelf_turn: Cell::new(0),
            shelves_private: Cell::new(false),
            epoch: Cell::new(0),
            restored: Cell::new(false),
            silent_restoring: Cell::new(false),
            show_adult: Cell::new(false),
            pending_collection: RefCell::new(None),
            on_played: RefCell::new(None),
            on_home_movies: RefCell::new(None),
            on_music_albums: RefCell::new(None),
            status_toast: RefCell::new(None),
            queue: Rc::clone(&queue),
            viewing: Viewing::new(queue),
            viewing_writable: Cell::new(false),
            viewing_directory: RefCell::new(crate::history::viewing_directory()),
            me: RefCell::new(Weak::new()),
        });
        *surface.me.borrow_mut() = Rc::downgrade(&surface);
        surface.follow_news();
        surface.follow_network();
        surface.wire_pages(&ruler);
        let me = Rc::downgrade(&surface);
        surface.viewing.set_notice(Rc::new(move |message: &str| {
            if let Some(me) = me.upgrade() {
                me.show_toast(message);
            }
        }));
        let me = Rc::downgrade(&surface);
        surface.viewing.set_on_stopped(Rc::new(move || {
            if let Some(me) = me.upgrade() {
                me.refresh_continuing();
            }
        }));

        for button in [&open_music_button, &computer_music] {
            let me = Rc::downgrade(&surface);
            button.connect_clicked(move |_| {
                let handler = me
                    .upgrade()
                    .and_then(|me| me.on_open_music.borrow().clone());
                if let Some(handler) = handler {
                    handler();
                }
            });
        }
        for button in [&open_file_button, &computer_file] {
            let me = Rc::downgrade(&surface);
            button.connect_clicked(move |_| {
                let handler = me.upgrade().and_then(|me| me.on_open_file.borrow().clone());
                if let Some(handler) = handler {
                    handler();
                }
            });
        }

        let me = Rc::downgrade(&surface);
        surface.sign_in_button.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.sign_in();
            }
        });
        let me = Rc::downgrade(&surface);
        surface.password_entry.connect_activate(move |_| {
            if let Some(me) = me.upgrade() {
                me.sign_in();
            }
        });
        let me = Rc::downgrade(&surface);
        surface.quick_connect_button.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.quick_connect();
            }
        });
        {
            let me = Rc::downgrade(&surface);
            surface
                .toolbar
                .account_show_adult
                .connect_clicked(move |_| {
                    if let Some(me) = me.upgrade() {
                        me.set_show_adult(!me.show_adult());
                    }
                });
        }
        {
            let me = Rc::downgrade(&surface);
            surface.toolbar.account_sign_out.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.sign_out();
                }
            });
        }
        let me = Rc::downgrade(&surface);
        surface.toolbar.back.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.back();
            }
        });
        let me = Rc::downgrade(&surface);
        surface.more_button.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.click_more();
            }
        });
        for (sort, row) in &surface.toolbar.sort_rows {
            let me = Rc::downgrade(&surface);
            let sort = *sort;
            row.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.toolbar.sort_button.popdown();
                    me.model.borrow_mut().sort = sort;
                    me.toolbar.show_sort(sort);
                    me.render_grid();
                }
            });
        }
        for (view, button) in [
            (LibraryView::Grid, &surface.toolbar.grid_tab),
            (LibraryView::List, &surface.toolbar.list_tab),
        ] {
            let me = Rc::downgrade(&surface);
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.choose_view(view);
                }
            });
        }
        let me = Rc::downgrade(&surface);
        surface.toolbar.view_toggle.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                let next = match me.toolbar.view.get() {
                    Some(LibraryView::Grid) => LibraryView::List,
                    _ => LibraryView::Grid,
                };
                me.choose_view(next);
            }
        });
        let me = Rc::downgrade(&surface);
        surface.toolbar.filter.connect_search_changed(move |entry| {
            if let Some(me) = me.upgrade() {
                let text = entry.text();
                // GTK tells a text later than it is set, also one that came with its page.
                if me.turning_page.get() || me.model.borrow().filter == text {
                    return;
                }
                me.model.borrow_mut().filter = text.to_string();
                me.render_grid();
            }
        });
        // Enter looks again after a search that failed.
        let me = Rc::downgrade(&surface);
        surface.toolbar.filter.connect_activate(move |_| {
            if let Some(me) = me.upgrade() {
                let failed = |found: &Found| found.error.is_some();
                if me.model.borrow().found.as_ref().is_some_and(failed) {
                    me.model.borrow_mut().drop_found();
                    me.status.set_visible(false);
                    me.render_grid();
                }
            }
        });
        // In a narrow window the filter is a field only while it is asked for: the title
        // gives it the row and gets it back when the field is left empty.
        let me = Rc::downgrade(&surface);
        surface
            .toolbar
            .filter_toggle
            .connect_toggled(move |toggle| {
                if let Some(me) = me.upgrade() {
                    me.toolbar.layout(
                        me.narrow.get(),
                        toggle.is_active(),
                        me.model.borrow().path.len() > 1,
                    );
                    if me.turning_page.get() {
                        // The viewer did not ask for the field.
                    } else if toggle.is_active() {
                        me.toolbar.filter.grab_focus();
                    } else if !me.toolbar.filter.text().is_empty() {
                        me.toolbar.filter.set_text("");
                    }
                }
            });
        let me = Rc::downgrade(&surface);
        surface.toolbar.filter.connect_stop_search(move |_| {
            if let Some(me) = me.upgrade() {
                me.toolbar.filter.set_text("");
                me.toolbar.filter_toggle.set_active(false);
            }
        });
        surface
    }

    /// What the two buttons of "This computer" do: open the Music page, open a file.
    pub(crate) fn set_local_actions(&self, open_music: Rc<dyn Fn()>, open_file: Rc<dyn Fn()>) {
        *self.on_open_music.borrow_mut() = Some(open_music);
        *self.on_open_file.borrow_mut() = Some(open_file);
    }

    /// A narrow window: the libraries on the left keep their names and give up their icons, Sort
    /// keeps only its icon and the filter becomes a field on request.
    pub(crate) fn set_narrow(&self, narrow: bool) {
        if self.narrow.replace(narrow) == narrow {
            return;
        }
        if narrow {
            self.page.add_css_class("is-narrow");
        } else {
            self.page.remove_css_class("is-narrow");
        }
        if !narrow {
            self.toolbar.filter_toggle.set_active(false);
        }
        self.sync_toolbar();
    }

    fn sync_toolbar(&self) {
        let depth = self.model.borrow().path.len();
        // "This computer" lists nothing to filter or sort: the two stay, inert.
        let computer = self.showing_computer.get();
        if computer {
            self.toolbar.show_view(None);
        }
        self.toolbar.filter.set_sensitive(!computer);
        self.toolbar.filter_toggle.set_sensitive(!computer);
        self.toolbar.sort_button.set_sensitive(!computer);
        self.toolbar.layout(
            self.narrow.get(),
            self.toolbar.filter_toggle.is_active(),
            depth > 1,
        );
        // The overview has an order of its own.
        self.toolbar.sort_button.set_visible(depth > 0);
    }

    /// How many albums the Music folder holds, for the not-connected page.
    pub(crate) fn set_local_albums(&self, albums: usize) {
        let title = local_albums_title(albums);
        for label in [&self.local_title, &self.computer_title] {
            if label.text() != title {
                label.set_text(&title);
            }
        }
    }

    pub(crate) fn set_on_played(&self, handler: PlayedHandler) {
        *self.on_played.borrow_mut() = Some(handler);
    }

    pub(crate) fn set_on_home_movies(&self, handler: HomeMoviesHandler) {
        *self.on_home_movies.borrow_mut() = Some(handler);
        self.notify_home_movies();
    }

    pub(crate) fn set_on_music_albums(&self, handler: MusicAlbumsHandler) {
        *self.on_music_albums.borrow_mut() = Some(handler);
        self.notify_music_albums();
    }

    fn notify_music_albums(&self) {
        let handler = self.on_music_albums.borrow().clone();
        if let Some(handler) = handler {
            // The handler may ask this surface for more (artwork, a backdrop): it runs with
            // no borrow of the model held.
            let (albums, textures) = {
                let model = self.model.borrow();
                (model.music_albums.clone(), model.textures.clone())
            };
            handler(&albums, &textures);
        }
    }

    fn fetch_music_albums_for_shell(&self) {
        self.albums_failed.set(None);
        self.albums_left.take();
        let roots: Vec<String> = self
            .model
            .borrow()
            .roots
            .iter()
            .filter(|r| is_music_collection(r))
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect();
        for root_id in roots {
            self.fetch_music_album_page(root_id, 0, false);
        }
    }

    /// The viewer looks: ask for the albums that did not come.
    pub(crate) fn read_rest_of_albums(&self) {
        for root in self.albums_left.take() {
            self.fetch_music_album_page(root, 0, false);
        }
    }

    fn albums_did_not_come(&self, root_id: String) {
        let mut left = self.albums_left.borrow_mut();
        if !left.contains(&root_id) {
            left.push(root_id);
        }
    }

    /// `again`: it was asked for a moment ago, and did not come.
    fn fetch_music_album_page(&self, root_id: String, offset: u64, again: bool) {
        // The Music page has a place of its own in the folder, beside that of the viewer.
        let request = json!({"action":"children","root":root_id,"parent":root_id,"offset":offset,
            "music":true,"reader":"albums"});
        let turn = self.policy_turn.get();
        self.send(request, move |me, reply| {
            if me.policy_turn.get() != turn {
                return; // a newer policy may hide some of these, and its answer lists the rest
            }
            if reply["accessDenied"] == true {
                me.withdraw(&reply);
                return;
            }
            if reply["error"].is_string() {
                if again {
                    me.albums_did_not_come(root_id);
                } else {
                    me.fetch_music_album_page(root_id, offset, true);
                }
                return;
            }
            let entries = reply["entries"].as_array().cloned().unwrap_or_default();
            let mut art_ids = Vec::new();
            let mut reached_limit = false;
            {
                let mut model = me.model.borrow_mut();
                for entry in entries {
                    if entry["kind"] != "MusicAlbum" {
                        continue;
                    }
                    let Some(id) = entry["id"].as_str() else {
                        continue;
                    };
                    if let Some(album) = model.music_albums.iter_mut().find(|a| a.id == id) {
                        if album.root_id != root_id && !album.other_roots.contains(&root_id) {
                            album.other_roots.push(root_id.clone());
                        }
                        continue;
                    }
                    if model.music_albums.len() >= MUSIC_ALBUM_PAGE_LIMIT {
                        reached_limit = true;
                        continue;
                    }
                    let artist = entry["artists"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .filter(|s| !s.is_empty());
                    let genres = entry["genres"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    let overview = entry["overview"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let has_artwork = entry["artwork"] == true;
                    if has_artwork && !model.textures.contains_key(id) {
                        art_ids.push(id.to_owned());
                    }
                    model.music_albums.push(RemoteMusicAlbum {
                        other_roots: Vec::new(),
                        root_id: root_id.clone(),
                        id: id.to_owned(),
                        title: entry_title(&entry).to_owned(),
                        artist,
                        year: entry_year(&entry).and_then(|y| u32::try_from(y).ok()),
                        genres,
                        overview,
                        has_artwork,
                    });
                }
            }
            me.notify_music_albums();
            if !art_ids.is_empty() {
                me.fetch_artwork(art_ids);
            }
            if !reached_limit
                && let Some(next_offset) = reply["nextOffset"].as_u64().filter(|n| *n > offset)
            {
                me.fetch_music_album_page(root_id, next_offset, false);
            }
        });
    }

    /// The songs of an album, or none when the server did not tell them.
    pub(crate) fn load_music_album_tracks(
        &self,
        root_id: String,
        album_id: String,
        done: impl FnOnce(Option<Vec<RemoteMusicTrack>>) + 'static,
    ) {
        let Some(me) = self.me() else { return };
        self.read_tracks(root_id, album_id, move |result| {
            if let Err(reason) = result.as_ref()
                && *reason != CHOOSE_ALBUM_AGAIN
            {
                me.show_toast(reason);
            }
            done(result.ok());
        });
    }

    fn read_tracks(
        &self,
        root_id: String,
        album_id: String,
        done: impl FnOnce(Result<Vec<RemoteMusicTrack>, &str>) + 'static,
    ) {
        let Some(me) = self.me() else { return };
        let key = (self.policy_turn.get(), root_id.clone(), album_id.clone());
        {
            let mut reads = self.album_reads.borrow_mut();
            let waiting = reads.entry(key.clone()).or_default();
            waiting.push(Box::new(done));
            if waiting.len() > 1 {
                return;
            }
        }
        self.track_page(root_id, album_id, 0, Vec::new(), move |result| {
            // A callback can draw the page and ask for songs again.
            let mut waiting = me.album_reads.borrow_mut().remove(&key).unwrap_or_default();
            if let Some(last) = waiting.pop() {
                for notify in waiting {
                    notify(result.clone());
                }
                last(result);
            }
        });
    }

    fn track_page(
        &self,
        root_id: String,
        album_id: String,
        offset: u64,
        mut tracks: Vec<RemoteMusicTrack>,
        done: impl FnOnce(Result<Vec<RemoteMusicTrack>, &str>) + 'static,
    ) {
        let request = json!({"action":"children","root":root_id,"parent":album_id,"offset":offset,
            "music":true,"reader":"albums"});
        let hidings = self.hidings.get();
        self.send(request, move |me, reply| {
            if me.hidings.get() != hidings {
                done(Err(CHOOSE_ALBUM_AGAIN));
                return;
            }
            if let Some(error) = reply["error"].as_str() {
                me.withdraw(&reply);
                done(Err(error));
                return;
            }
            tracks.extend(
                reply["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| row["folder"] != true && row["kind"] == "Audio")
                    .filter_map(|row| {
                        let id = row["id"].as_str()?.to_owned();
                        Some(RemoteMusicTrack {
                            id,
                            disc: row["disc"].as_u64().unwrap_or(1) as u32,
                            number: row["number"].as_u64().and_then(|n| u32::try_from(n).ok()),
                            title: entry_title(row).to_owned(),
                            duration: row["duration"].as_f64(),
                        })
                    }),
            );
            if let Some(next) = reply["nextOffset"].as_u64().filter(|n| *n > offset) {
                me.track_page(root_id, album_id, next, tracks, done);
            } else {
                tracks.sort_by_key(|t| (t.disc, t.number.unwrap_or(u32::MAX)));
                done(Ok(tracks));
            }
        });
    }

    pub(crate) fn play_remote_music_album(
        &self,
        root_id: String,
        album_id: String,
        tracks: Vec<RemoteMusicTrack>,
        start_index: usize,
        shuffle: bool,
        enqueue_only: bool,
    ) {
        let private = self.state.borrow().private_session;
        let choice = if enqueue_only {
            self.click_on_up_next()
        } else if start_index < tracks.len() {
            self.choose_album()
        } else {
            Choice::default() // an album without songs replaces nothing
        };
        self.play_chosen_album(
            root_id,
            album_id,
            tracks,
            start_index,
            shuffle,
            enqueue_only,
            private,
            choice,
        );
    }

    /// The viewer chose an album: it counts from now on, and not once its songs are there.
    fn choose_album(&self) -> Choice {
        self.returning.take();
        let choice = crate::playlist_ops::choose(&self.state);
        let private = self.state.borrow().private_session;
        let failure = IncomingQueue::replace(
            &mut self.incoming.borrow_mut(),
            choice,
            MediaLane::Music,
            private,
        );
        if let Some(message) = failure {
            self.show_toast(&message);
        }
        choice
    }

    /// Up Next on an album is no choice of what plays. Its number tells whether an album was chosen
    /// before it or after.
    fn click_on_up_next(&self) -> Choice {
        self.state.borrow_mut().last_choice.arrives()
    }

    fn is_last(&self, choice: Choice) -> bool {
        crate::playlist_ops::is_last_choice(&self.state, choice)
    }

    fn album_failed(&self, choice: Choice, reason: &str) {
        let message = self
            .settled(choice)
            .map(|open| open.failure(reason, self.state.borrow().private_session));
        self.show_toast(message.as_deref().unwrap_or(reason));
    }

    /// Whether the last choice is a film or an album that the server has not answered yet.
    pub(crate) fn has_a_choice_on_its_way(&self) -> bool {
        let incoming = self.incoming.borrow();
        let returning = self.returning.borrow();
        [
            incoming.as_ref().map(|open| open.choice),
            returning.as_ref().map(|film| film.choice),
        ]
        .into_iter()
        .flatten()
        .any(|choice| self.is_last(choice))
    }

    /// The same for an album whose songs are not known yet: read them, tell `read`, and play. It
    /// is chosen now, in the session that is on now.
    pub(crate) fn read_and_play_album(
        &self,
        root_id: String,
        album_id: String,
        start_index: usize,
        shuffle: bool,
        enqueue_only: bool,
        read: impl FnOnce(Option<&Vec<RemoteMusicTrack>>) + 'static,
    ) {
        let Some(me) = self.me() else { return };
        let private = self.state.borrow().private_session;
        let choice = if enqueue_only {
            self.click_on_up_next()
        } else {
            self.choose_album()
        };
        self.plays_asked.set(self.plays_asked.get() + 1);
        self.read_tracks(root_id.clone(), album_id.clone(), move |tracks| {
            read(tracks.as_ref().ok());
            match tracks {
                _ if !enqueue_only && !me.is_last(choice) => {
                    me.settled(choice);
                }
                Ok(tracks) => me.play_chosen_album(
                    root_id,
                    album_id,
                    tracks,
                    start_index,
                    shuffle,
                    enqueue_only,
                    private,
                    choice,
                ),
                Err(reason) => me.album_failed(choice, reason),
            }
            // Not before the album itself is asked for: a policy waits for that too.
            me.plays_asked.set(me.plays_asked.get().saturating_sub(1));
        });
    }

    #[expect(clippy::too_many_arguments)]
    fn play_chosen_album(
        &self,
        root_id: String,
        album_id: String,
        tracks: Vec<RemoteMusicTrack>,
        start_index: usize,
        shuffle: bool,
        enqueue_only: bool,
        private: bool,
        choice: Choice,
    ) {
        if start_index >= tracks.len() {
            self.album_failed(choice, "No playable tracks in this album.");
            return;
        }
        let mut ordered: Vec<_> = tracks.into_iter().map(|t| t.id).collect();
        if shuffle {
            crate::music_lane::shuffle_album(&mut ordered);
        }
        self.queue_chosen_songs(
            root_id,
            album_id,
            ordered,
            start_index,
            enqueue_only,
            private,
            choice,
        );
    }

    pub(crate) fn set_status_toast(&self, toast: Rc<crate::StatusToast>) {
        *self.status_toast.borrow_mut() = Some(toast);
    }

    fn show_toast(&self, message: &str) {
        if let Some(toast) = self.status_toast.borrow().as_ref() {
            toast.show(message);
        }
    }

    pub(crate) fn has_saved_session() -> bool {
        load_saved_session().is_some()
    }

    pub(crate) fn saved_session_server() -> Option<String> {
        load_saved_session().map(|saved| saved.server)
    }

    pub(crate) fn open_collection(&self, collection: &str) {
        if self.model.borrow().user.is_none() {
            *self.pending_collection.borrow_mut() = Some(collection.to_owned());
            self.shown();
            return;
        }
        let target = {
            let model = self.model.borrow();
            model
                .roots
                .iter()
                .find(|root| {
                    root["id"] == collection
                        || root["title"]
                            .as_str()
                            .is_some_and(|t| t.eq_ignore_ascii_case(collection))
                })
                .or_else(|| {
                    model.roots.iter().find(|root| {
                        root["collection"]
                            .as_str()
                            .is_some_and(|c| c.eq_ignore_ascii_case(collection))
                    })
                })
                .cloned()
        };
        if let Some(root) = target {
            self.enter_library(&root);
        } else if self.send_owed_policy() {
            // Its answer lists the libraries anew, and then this one opens.
            *self.pending_collection.borrow_mut() = Some(collection.to_owned());
        } else {
            self.open_root("");
        }
    }

    pub(crate) fn play_home_movie(&self, id: String, resume_at: f64) {
        self.show_toast("Opening from Jellyfin…");
        self.play_video_with_resume(id, resume_at);
    }

    /// The session client, which the server for phones browses as well.
    pub(crate) fn client(&self) -> Arc<Mutex<Jellyfin>> {
        Arc::clone(&self.client.borrow())
    }

    /// Play what a paired phone chose, the way a click here would.
    pub(crate) fn play_for_phone(&self, id: String, start: VideoStart, phone: PhonePlay) {
        self.open_video(id, None, start, Some(phone));
    }

    /// Quietly restore a saved sign-in on startup so Home's `Movies ›` shelf and Overview are
    /// ready without forcing the user onto the Library tab first.
    pub(crate) fn auto_restore_and_fetch_home_movies(&self) {
        if self.state.borrow().private_session
            || self.model.borrow().user.is_some()
            || self.restored.get()
            || self.silent_restoring.get()
        {
            return;
        }
        let Some(saved) = load_saved_session() else {
            return;
        };
        self.renew_client();
        self.restored.set(true);
        self.silent_restoring.set(true);
        self.server_entry.set_text(&saved.server);
        let epoch = self.epoch.get();
        self.send(
            json!({"action":"restore","server":saved.server,"credential":saved.credential}),
            move |me, reply| {
                me.silent_restoring.set(false);
                if me.epoch.get() != epoch {
                    return;
                }
                me.queue_still_waits(&reply);
                if reply["expired"] == true {
                    forget_saved_session();
                    me.restored.set(false);
                    if me.content.visible_child_name().as_deref() == Some("connecting") {
                        me.content.set_visible_child_name("signin");
                        me.set_notice(Some(
                            "Your saved Jellyfin sign-in has expired. Sign in again.",
                        ));
                    }
                    return;
                }
                match reply["user"].as_str() {
                    Some(user) => {
                        let interactive =
                            me.content.visible_child_name().as_deref() == Some("connecting");
                        me.apply_visibility_mode(user.to_owned(), false, !interactive);
                    }
                    None => {
                        me.restored.set(false);
                        if me.content.visible_child_name().as_deref() == Some("connecting") {
                            me.content.set_visible_child_name("signin");
                            me.set_notice(Some(&format!(
                                "{} Your sign-in is still saved.",
                                reply["error"]
                                    .as_str()
                                    .unwrap_or("Couldn’t reconnect to Jellyfin.")
                            )));
                        }
                    }
                }
            },
        );
    }

    /// The Library page became visible: restore a saved sign-in once.
    pub(crate) fn shown(&self) {
        if self.model.borrow().user.is_some() {
            self.content.set_visible_child_name("browse");
            if self.send_owed_policy() {
                return; // its answer opens the collection
            }
            self.read_rest_of_albums();
            if !self.closed_libraries.borrow().is_empty() {
                self.load_shelves(); // one of them can be open by now
            } else {
                self.ask_owed_recent();
            }
            let pending = self.pending_collection.borrow_mut().take();
            if let Some(pending) = pending {
                self.open_collection(&pending);
            }
            return;
        }
        if self.silent_restoring.get() {
            self.set_notice(None);
            self.content.set_visible_child_name("connecting");
            return;
        }
        if self.state.borrow().private_session || self.restored.replace(true) {
            return;
        }
        let Some(saved) = load_saved_session() else {
            return;
        };
        self.renew_client();
        self.server_entry.set_text(&saved.server);
        self.set_notice(None);
        self.content.set_visible_child_name("connecting");
        let epoch = self.epoch.get();
        self.send(
            json!({"action":"restore","server":saved.server,"credential":saved.credential}),
            move |me, reply| {
                if me.epoch.get() != epoch {
                    return;
                }
                me.queue_still_waits(&reply);
                if reply["expired"] == true {
                    forget_saved_session();
                    me.content.set_visible_child_name("signin");
                    me.set_notice(Some(
                        "Your saved Jellyfin sign-in has expired. Sign in again.",
                    ));
                    return;
                }
                match reply["user"].as_str() {
                    Some(user) => me.apply_visibility(user.to_owned(), false),
                    None => {
                        // A network failure keeps the saved sign-in: the next visit retries.
                        me.restored.set(false);
                        me.content.set_visible_child_name("signin");
                        me.set_notice(Some(&format!(
                            "{} Your sign-in is still saved.",
                            reply["error"]
                                .as_str()
                                .unwrap_or("Couldn’t reconnect to Jellyfin.")
                        )));
                    }
                }
            },
        );
    }

    fn me(&self) -> Option<Rc<Self>> {
        self.me.borrow().upgrade()
    }

    /// Queue one request; it runs on a worker after the ones before it, and `done` sees the
    /// reply on the main thread.
    fn send(&self, request: Value, done: impl FnOnce(&Rc<Self>, Value) + 'static) {
        self.send_while(request, || true, done);
    }

    /// The same for a request that goes unsent when it is not `wanted` any more in its turn.
    fn send_while(
        &self,
        request: Value,
        wanted: impl Fn() -> bool + 'static,
        done: impl FnOnce(&Rc<Self>, Value) + 'static,
    ) {
        let Some(me) = self.me() else { return };
        let session = self.client.borrow().clone();
        self.queue
            .push(Arc::clone(&session), &request, wanted, move |reply| {
                // Navigation changes the page epoch, but album and artwork requests
                // belong to the whole account. A retired client cannot publish replies.
                if !Arc::ptr_eq(&session, &me.client.borrow()) {
                    return;
                }
                if reply["expired"] == true && me.model.borrow().user.is_some() {
                    // From Home or Music nobody sees the page that says so.
                    let asked = me.returning.borrow().is_some() || me.plays_asked.get() > 0;
                    let pending = me.incoming.take().filter(|open| me.is_last(open.choice));
                    me.leave_account(true);
                    let message = "Your Jellyfin sign-in has expired. Sign in again.";
                    me.set_notice(Some(message));
                    if asked {
                        let failure = pending
                            .map(|open| open.failure(message, me.state.borrow().private_session));
                        me.show_toast(failure.as_deref().unwrap_or(message));
                    }
                    return;
                }
                done(&me, reply);
            });
    }

    /// Where the core keeps the places of the signed-in account, unless the session is private.
    fn viewing_place(&self) -> Option<ViewingPlace> {
        let state = self.state.borrow();
        if state.private_session {
            return None;
        }
        Some(ViewingPlace {
            directory: self.viewing_directory.borrow().clone()?,
            retention_days: crate::jellyfin_viewing::retention_days(
                state.settings.history_retention().days(),
            ),
        })
    }

    /// One engine poll: whether a video from anywhere plays or opens. No frames are made then.
    pub(crate) fn stills_give_way(&self, to_video: bool) {
        let waited = self
            .stills_wait
            .swap(to_video, std::sync::atomic::Ordering::AcqRel);
        if waited && !to_video {
            self.make_next_still();
        }
    }

    /// One engine poll: the media open now, where its playhead is, and whether the session
    /// is private. Takes no borrow of the player state.
    pub(crate) fn follow_playback(
        &self,
        open: Option<&str>,
        playhead: Option<Playhead>,
        private: bool,
    ) {
        if private {
            if let (Some(open), Some(at)) = (open, playhead) {
                okp_core::jellyfin::film_in_private(open, at.position, at.playing);
            }
        } else {
            if let Some(open) = open {
                okp_core::jellyfin::film_in_public(open);
            }
            self.leave_private_policy();
            self.retry_policy(open);
            self.follow_restored(open, playhead);
        }
        self.viewing.follow(open, playhead, private);
        if self.shelves_private.replace(private) != private {
            self.shelves_changed();
            if !private {
                self.refresh_continuing();
            }
        }
    }

    /// The engine played `stream` to its end.
    pub(crate) fn reached_end(&self, stream: &str) {
        self.viewing.reached_end(stream);
    }

    /// `stream` played to its end and begins again in the open player.
    pub(crate) fn repeated(&self, stream: &str) {
        self.viewing.repeated(stream);
    }

    /// The connection broke when `stream` was at `place`.
    pub(crate) fn cut_short(&self, stream: &str, place: f64) {
        self.viewing.cut_short(stream, place);
    }

    /// The player closes: the last place is saved on the thread returned.
    pub(crate) fn finish_viewing(&self) -> Option<std::thread::JoinHandle<()>> {
        self.viewing.finish()
    }

    /// The viewer cleared the history: the places in films go too, here only and never on
    /// Jellyfin. `films` are open or set aside. Returns whether the places could be removed.
    /// Takes no borrow of the player state.
    pub(crate) fn clear_viewing(&self, films: &[String]) -> bool {
        self.viewing.places_cleared();
        let signed_in = self.model.borrow().user.is_some();
        let films: Vec<_> = films.iter().map(String::as_str).collect();
        let directory = self.viewing_directory.borrow().clone();
        let cleared = okp_core::jellyfin::places_cleared(directory, &films, signed_in);
        if signed_in && self.viewing_writable.get() {
            // A shelf still on its way tells of places that are gone by then.
            let turn = self.new_shelf_turn();
            self.send(json!({"action":"clearviewing"}), move |me, reply| {
                if let Some(error) = reply["error"].as_str() {
                    me.show_toast(error);
                    return;
                }
                me.take_shelf(turn, &reply);
            });
            // The turn before this one may still have waited for the hidden folders.
            self.follow_folders(turn, false);
        }
        cleared
    }

    /// The setting for how long history is kept changed.
    pub(crate) fn retain_viewing(&self, days: i64) {
        if self.model.borrow().user.is_none() || !self.viewing_writable.get() {
            return; // the next sign-in passes it with the policy
        }
        let days = crate::jellyfin_viewing::retention_days(days);
        self.send(
            json!({"action":"retainviewing","days":days}),
            |me, reply| {
                if let Some(error) = reply["error"].as_str() {
                    me.show_toast(error);
                }
                me.refresh_continuing();
            },
        );
    }

    fn set_notice(&self, text: Option<&str>) {
        self.notice.set_visible(text.is_some());
        self.notice.set_text(text.unwrap_or(""));
        if text.is_some() {
            self.page.add_css_class("has-notice");
        } else {
            self.page.remove_css_class("has-notice");
        }
    }

    fn set_busy(&self, busy: bool) {
        self.model.borrow_mut().busy = busy;
        self.sign_in_button.set_sensitive(!busy);
        self.quick_connect_button.set_sensitive(!busy);
    }

    fn server_address(&self) -> Option<String> {
        let server = self.server_entry.text().trim().to_owned();
        if server.is_empty() {
            self.set_notice(Some("Enter your Jellyfin server address."));
            return None;
        }
        Some(server)
    }

    fn sign_in(&self) {
        if self.model.borrow().busy {
            return;
        }
        let Some(server) = self.server_address() else {
            return;
        };
        let username = self.user_entry.text().trim().to_owned();
        if username.is_empty() {
            self.set_notice(Some("Enter your Jellyfin username."));
            return;
        }
        let password = self.password_entry.text().to_string();
        self.password_entry.set_text("");
        self.begin_attempt();
        let remember = self.keep_signed_in.is_active();
        let epoch = self.epoch.get();
        self.send(
            json!({"action":"login","server":server,"username":username,"password":password}),
            move |me, reply| me.finish_attempt(epoch, reply, remember),
        );
    }

    fn quick_connect(&self) {
        if self.model.borrow().busy {
            return;
        }
        let Some(server) = self.server_address() else {
            return;
        };
        self.begin_attempt();
        let remember = self.keep_signed_in.is_active();
        let epoch = self.epoch.get();
        self.send(
            json!({"action":"connect","server":server}),
            move |me, reply| me.finish_attempt(epoch, reply, remember),
        );
    }

    fn begin_attempt(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.set_busy(true);
        self.set_notice(None);
        self.quick_connect_code.set_visible(false);
    }

    fn finish_attempt(&self, epoch: u64, reply: Value, remember: bool) {
        if self.epoch.get() != epoch {
            return;
        }
        if let Some(user) = reply["user"].as_str() {
            self.set_busy(false);
            self.quick_connect_code.set_visible(false);
            self.apply_visibility(user.to_owned(), remember);
            return;
        }
        if let Some(code) = reply["code"].as_str() {
            // Pairing stays busy until approved or failed; poll on the core's cadence.
            let link = reply["quickConnectURL"].as_str().unwrap_or("");
            self.quick_connect_code.set_text(&format!(
                "Quick Connect code: {code}\nApprove it in Jellyfin (Settings › Quick Connect){}",
                if link.is_empty() {
                    String::new()
                } else {
                    format!("\n{link}")
                }
            ));
            self.quick_connect_code.set_visible(true);
            let Some(me) = self.me() else { return };
            glib::timeout_add_local_once(QUICK_CONNECT_POLL, move || {
                if me.epoch.get() != epoch {
                    return;
                }
                me.send(json!({"action":"poll"}), move |me, reply| {
                    me.finish_attempt(epoch, reply, remember)
                });
            });
            return;
        }
        self.set_busy(false);
        self.quick_connect_code.set_visible(false);
        self.set_notice(Some(
            reply["error"].as_str().unwrap_or("Could not sign in."),
        ));
    }

    /// Whether adult-labelled Jellyfin libraries and items are shown for this session.
    pub(crate) fn show_adult(&self) -> bool {
        self.show_adult.get()
    }

    /// Whether a Jellyfin user session is currently signed in.
    pub(crate) fn is_signed_in(&self) -> bool {
        self.model.borrow().user.is_some()
    }

    /// Update the per-session adult-content visibility policy and reload libraries immediately.
    pub(crate) fn set_show_adult(&self, enabled: bool) {
        let was = self.show_adult.replace(enabled);
        self.toolbar.set_show_adult(enabled);
        if was == enabled {
            return;
        }
        if was && !enabled {
            self.hide_at_once();
        }
        self.send_new_policy();
    }

    /// Mark a library as adult, or take the mark away. A marked one is hidden like all adult
    /// content: everywhere, until "Show adult content" is turned on.
    fn set_library_adult(&self, id: &str, title: &str, adult: bool) {
        let (marked, saved) = {
            let settings = &mut self.state.borrow_mut().settings;
            let marked = settings.set_library_adult(id, adult);
            (marked, settings.save())
        };
        if !marked {
            self.show_toast("Couldn’t mark this library.");
            return;
        }
        if adult {
            self.plain_roots.borrow_mut().remove(id);
        }
        if self.show_adult.get() {
            self.render_collections(); // nothing is hidden now, and its menu offers the other
        } else {
            if adult {
                self.hide_at_once();
            }
            self.send_new_policy();
        }
        if let Err(error) = saved {
            eprintln!("Failed to save the adult libraries: {error}");
            self.show_toast("Changed until OK Player closes. Couldn’t save the setting.");
        } else if !adult {
            self.show_toast(&format!("“{title}” is not an adult library any more"));
        } else if self.show_adult.get() {
            self.show_toast(&format!(
                "“{title}” is an adult library. It hides when “Show adult content” is off"
            ));
        } else {
            self.show_toast("The library is hidden. “Show adult content” brings it back");
        }
    }

    /// What was listed or chosen so far may be adult content, which is hidden from now on.
    fn hide_at_once(&self) {
        let film = self.returning.borrow().as_ref().map(|f| f.stream.clone());
        let returns = film.is_some_and(|film| self.still_returns(&film));
        crate::queue_resume::wait_again(&self.state, true);
        crate::music_lane::retire_jellyfin(&self.state);
        self.hidings.set(self.hidings.get() + 1);
        self.hide_catalogue();
        self.forget_songs(okp_core::jellyfin::is_direct_play);
        self.returning.take();
        if returns {
            self.tell(CHOOSE_FILM_AGAIN);
        }
    }

    fn send_new_policy(&self) {
        let user = self.model.borrow().user.clone();
        if let Some(user) = user {
            self.epoch.set(self.epoch.get() + 1);
            self.apply_visibility_mode(user, false, false);
        }
    }

    /// Adult content is hidden from now on, also when the server is away. What it did not say of
    /// the rest yet is not shown either: the answer to the policy lists what is allowed.
    fn hide_catalogue(&self) {
        let in_library = {
            let mut model = self.model.borrow_mut();
            let plain = self.plain_roots.borrow();
            let known = |root: &Value| root["id"].as_str().is_some_and(|id| plain.contains(id));
            model.roots.retain(known);
            let in_library = !model.path.is_empty();
            model.path.clear();
            model.forget_lists();
            in_library
        };
        if in_library {
            self.show_filter("");
        }
        self.close_panel(false);
        self.close_title_windows();
        self.show_loading();
        self.render_collections();
        self.render_grid();
        self.notify_home_movies();
        self.notify_music_albums();
    }

    fn close_title_windows(&self) {
        crate::close_library_media_info(&self.state);
        for photo in self.photo_windows.take() {
            if let Some(photo) = photo.upgrade() {
                photo.destroy();
            }
        }
    }

    /// Apply the content policy, then load the libraries. Required after every sign-in.
    fn apply_visibility(&self, user: String, remember: bool) {
        self.apply_visibility_mode(user, remember, false);
    }

    fn apply_visibility_mode(&self, user: String, remember: bool, quiet: bool) {
        let private = self.state.borrow().private_session;
        self.resume_turn.set(self.resume_turn.get() + 1);
        let open = self.state.borrow().current_url.clone();
        self.viewing.hold(open.as_deref()); // its last place is queued ahead
        self.policy_sent.set(Some(private));
        self.viewing_writable.set(false);
        self.policy_owed.set(true); // also when the viewer goes elsewhere and the answer is void
        self.new_shelf_turn();
        self.forget_read_ahead();
        self.model.borrow_mut().kept.clear();
        let show_adult = self.show_adult.get();
        let adult_libraries = self.state.borrow().settings.adult_libraries();
        let viewing = self.viewing_place();
        let request = visibility_request(show_adult, adult_libraries, private, viewing.as_ref());
        let epoch = self.epoch.get();
        let turn = self.policy_turn.get() + 1;
        self.policy_turn.set(turn);
        self.send(request, move |me, reply| {
            // The client applies this policy, wherever the viewer went meanwhile. Only the page
            // is theirs then. Before the first policy there is nowhere to go but back.
            let stays = me.epoch.get() != epoch;
            if me.policy_turn.get() != turn || (stays && me.model.borrow().user.is_none()) {
                return;
            }
            if reply["error"].is_null() && !show_adult {
                let roots = reply["libraries"].as_array().into_iter().flatten();
                let ids = roots.filter_map(|root| root["id"].as_str());
                *me.plain_roots.borrow_mut() = ids.map(str::to_owned).collect();
            }
            if reply["error"].is_null() && me.show_adult.get() != show_adult {
                // Switched before the first policy was there: nobody was signed in yet to send
                // another one for.
                me.apply_visibility_mode(user, remember, quiet);
                return;
            }
            me.policy_owed.set(false);
            me.policy_sent.set(None);
            me.viewing_writable
                .set(crate::jellyfin_viewing::keeps_places(&reply, private));
            me.viewing.go_on();
            crate::queue_resume::wait_again(&me.state, false);
            crate::music_lane::drop_withdrawn_album(&mut me.state.borrow_mut());
            if reply["error"].is_string() || reply["expired"] == true {
                me.restored.set(false);
                me.unusable_client.set(me.model.borrow().user.is_none());
                me.policy_owed.set(me.model.borrow().user.is_some());
                me.policy_failed.set(Some(Instant::now()));
                if me.model.borrow().user.is_some() {
                    me.albums_failed.set(Some(Instant::now())); // they come with the policy
                }
                me.queue_still_waits(&reply);
                let error = reply["error"].as_str();
                let error = error.unwrap_or("Couldn’t verify access to your library.");
                me.policy_error.replace(Some(error.to_owned()));
                let clicked = me.is_signed_in() && me.pending_collection.take().is_some();
                if clicked
                    || !quiet
                    || me.content.visible_child_name().as_deref() == Some("connecting")
                {
                    if me.model.borrow().user.is_none() {
                        me.content.set_visible_child_name("signin");
                    }
                    me.set_notice(Some(error));
                }
                return;
            }
            me.policy_error.take();
            let roots = reply["libraries"].as_array().cloned().unwrap_or_default();
            // Not in a library that this policy hides.
            let stays = (stays || me.library_waits())
                && me.model.borrow().path.first().is_none_or(|folder| {
                    folder.root.is_empty() || roots.iter().any(|root| root["id"] == *folder.root)
                });
            me.accept_account(reply["preferenceProfile"].as_str());
            me.policy_applied(reply["playlistProfile"].as_str(), private);
            let left_library = {
                let mut model = me.model.borrow_mut();
                model.user = Some(user.clone());
                model.roots = roots;
                let left_library = !stays && !model.path.is_empty();
                if !stays {
                    model.path.clear();
                }
                // The old shelves may list what this policy hides.
                model.forget_lists();
                model.folder_status = Some(LOADING_FOLDERS);
                left_library
            };
            if left_library {
                me.show_filter("");
            }
            me.notify_home_movies();
            me.notify_music_albums();
            me.set_notice(None);
            me.toolbar.set_account(&user);
            if !stays {
                me.content.set_visible_child_name("browse");
            }
            me.render_collections();
            me.resume_queue(None);
            me.fetch_music_albums_for_shell();
            let pending = me.pending_collection.borrow_mut().take();
            if let Some(pending) = pending {
                me.open_collection(&pending);
                me.load_shelves();
            } else if stays {
                me.load_shelves();
                me.read_library_anew();
            } else {
                me.show_overview();
            }
            if remember && !private {
                me.remember_sign_in();
            }
        });
    }

    fn remember_sign_in(&self) {
        self.send(json!({"action":"credential"}), |me, reply| {
            let (Some(server), Some(credential)) =
                (reply["server"].as_str(), reply["credential"].as_str())
            else {
                return;
            };
            let saved = SavedSession {
                server: server.to_owned(),
                credential: credential.to_owned(),
            };
            if !store_saved_session(&saved) {
                me.set_notice(Some(
                    "Signed in for this session only. Couldn’t save the Jellyfin sign-in.",
                ));
            }
        });
    }

    fn sign_out(&self) {
        self.leave_account(false);
    }

    /// After an expired sign-in a film parked by a song waits for the same account.
    fn leave_account(&self, expired: bool) {
        self.epoch.set(self.epoch.get() + 1);
        // The place belongs to the account that opened the film: it is saved before the
        // sign-out, which is queued after it.
        self.viewing.stop(false);
        self.viewing_writable.set(false);
        self.policy_sent.set(None);
        self.plays_asked.set(0);
        self.album_reads.borrow_mut().clear();
        self.incoming.take();
        self.recent_owed.set(false);
        self.closed_libraries.take();
        self.chosen_title.take();
        crate::queue_resume::title_given_up(&mut self.state.borrow_mut(), None);
        self.albums_failed.set(None);
        self.albums_left.take();
        self.policy_error.take();
        self.plain_roots.take();
        self.close_title_windows();
        self.returning.take();
        self.new_shelf_turn();
        crate::queue_resume::wait_again(&self.state, true);
        let account = self.account.take();
        if !expired
            && let Some(account) = account
                .as_ref()
                .cloned()
                .or_else(|| self.parked_account.take())
            && let Err(error) = self
                .state
                .borrow_mut()
                .server_film
                .memory
                .choices
                .remove_subtitle_editions(&account, None)
        {
            eprintln!("Could not remove stored Jellyfin subtitles: {error}");
        }
        if expired && account.is_some() {
            crate::music_lane::retire_jellyfin_but_parked_film(&self.state);
            if self.show_adult.get() {
                // The next sign-in hides adult content, and nobody said yet what this film is.
                crate::music_lane::unname_parked_film(&mut self.state.borrow_mut());
            }
            *self.parked_account.borrow_mut() = account;
        } else {
            crate::music_lane::retire_jellyfin(&self.state);
        }
        forget_saved_session();
        *self.model.borrow_mut() = Model::default();
        self.show_filter("");
        self.queue.sign_out(self.client.take());
        self.follow_news();
        self.pending_collection.borrow_mut().take();
        self.restored.set(false);
        self.silent_restoring.set(false);
        self.show_adult.set(false);
        self.toolbar.set_show_adult(false);
        self.showing_computer.set(false);
        self.browse_stack.set_visible_child_name("grid");
        self.toolbar.set_account("");
        self.notify_home_movies();
        self.notify_music_albums();
        self.playlist_profile.take();
        self.earlier_profiles.take();
        self.unusable_client.set(false);
        self.queue_still_waits(&Value::Null);
        self.set_busy(false);
        self.content.set_visible_child_name("signin");
        self.set_notice(None);
        self.toolbar.set_collections(&[], &[], "");
        self.close_panel(false);
        self.forget_pending_inside();
        self.forget_read_ahead();
        self.clear_shelves();
        self.clear_grid();
    }

    /// The libraries in the list on the left, with the one shown marked.
    fn render_collections(&self) {
        let roots = self.model.borrow().roots.clone();
        let marked = self.state.borrow().settings.adult_libraries();
        let active = self.active_library();
        if self.toolbar.set_collections(&roots, &marked, &active) {
            self.wire_collection_rows();
        }
        self.sync_toolbar();
    }

    /// Every library opens with one press. Wired when the list is built anew.
    fn wire_collection_rows(&self) {
        for (id, button) in self.toolbar.collection_buttons() {
            let me = self.me.borrow().clone();
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.open_root(&id);
                }
            });
        }
        let roots = self.model.borrow().roots.clone();
        let marked = self.state.borrow().settings.adult_libraries();
        for (id, button) in self.toolbar.collection_buttons() {
            // Not the overview, and not this computer.
            if let Some(root) = roots.iter().find(|root| root["id"] == *id) {
                let title = root["title"].as_str().unwrap_or("Library");
                self.add_library_menu(&button, &id, title, marked.contains(&id));
            }
        }
    }

    /// A right click on a library offers to mark it as adult, or to take the mark away.
    fn add_library_menu(&self, button: &gtk::Button, id: &str, title: &str, adult: bool) {
        let menu = gtk::Popover::new();
        menu.add_css_class("okp-browse-popover");
        menu.add_css_class("okp-library-adult-menu");
        menu.set_has_arrow(false);
        menu.set_position(gtk::PositionType::Bottom);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.add_css_class("okp-topbar-menu");
        let label = if adult {
            "Remove adult mark"
        } else {
            "Mark as adult"
        };
        let (row, _) = crate::top_bar::menu_row(label, "", false);
        list.append(&row);
        menu.set_child(Some(&list));
        menu.set_parent(button);
        button.connect_destroy({
            let menu = menu.clone();
            move |_| menu.unparent()
        });
        let secondary = gtk::GestureClick::new();
        secondary.set_button(gdk::BUTTON_SECONDARY);
        secondary.connect_pressed({
            let menu = menu.downgrade();
            move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if let Some(menu) = menu.upgrade() {
                    menu.popup();
                }
            }
        });
        button.add_controller(secondary);
        let (me, menu) = (self.me.borrow().clone(), menu.downgrade());
        let (id, title) = (id.to_owned(), title.to_owned());
        row.connect_clicked(move |_| {
            if let Some(menu) = menu.upgrade() {
                menu.popdown();
            }
            let (me, id, title) = (me.clone(), id.clone(), title.clone());
            // Afterwards: this rebuilds the row that the menu belongs to.
            glib::idle_add_local_once(move || {
                if let Some(me) = me.upgrade() {
                    me.set_library_adult(&id, &title, !adult);
                }
            });
        });
    }

    /// The client opens nothing until the policy that is due gets through. The viewer does not wait
    /// for its next turn: it goes now, and what is asked for after it is answered under it.
    fn send_owed_policy(&self) -> bool {
        if !self.sends_owed_policy() {
            return false;
        }
        let private = self.state.borrow().private_session;
        if self.policy_sent.get() != Some(private) {
            if private {
                // A private session may browse, but must never resume the public queue.
                let user = self.model.borrow().user.clone();
                if let Some(user) = user {
                    self.apply_visibility_mode(user, false, true);
                }
            } else {
                self.resume_queue(None);
            }
        }
        true
    }

    /// The same for what is inside a library. The client has to list the library anew before that
    /// opens, so the library opens then, unless the viewer goes elsewhere meanwhile. A second click
    /// waits for the same answer.
    fn policy_goes_first(&self, collection: &str) -> bool {
        self.send_owed_policy();
        let waits = self.policy_sent.get().is_some();
        *self.pending_collection.borrow_mut() = waits.then(|| collection.to_owned());
        waits
    }

    /// Show `root` from its start. When a policy is due that goes first, and the page says that the
    /// library is on its way.
    fn enter_library(&self, root: &Value) {
        let Some(id) = root["id"].as_str() else {
            return;
        };
        self.pending_collection.take(); // this choice is the later one
        self.send_owed_policy();
        self.epoch.set(self.epoch.get() + 1);
        self.leave_page();
        self.showing_computer.set(false);
        self.browse_stack.set_visible_child_name("grid");
        self.set_notice(None); // it was about another one
        // As it was before, when it was open already. What changed since comes behind it.
        let known = self.model.borrow_mut().kept.remove(id);
        let known = known.filter(|_| !self.policy_owed.get());
        let is_known = known.is_some();
        let folder = known.map(|known| Folder {
            opened: NEXT_OPENING.fetch_add(1, Ordering::Relaxed),
            ..known
        });
        let Some(folder) = folder.or_else(|| library_folder(root)) else {
            return;
        };
        self.model.borrow_mut().path = vec![folder];
        self.show_filter("");
        self.render_collections();
        if is_known {
            self.show_loading();
            self.render_grid();
            self.go_to_place(true);
            self.read_behind(&json!({"root":id, "parent":id}));
            self.show_loading();
        } else {
            self.go_to_place(false);
            self.load_more();
        }
    }

    /// Another page follows: this one is kept as it is, and its title leaves the panel.
    fn leave_page(&self) {
        self.remember_place();
        self.close_panel(false);
        self.forget_pending_inside();
        self.model.borrow_mut().keep_library();
    }

    /// The library on screen could not be read.
    fn library_waits(&self) -> bool {
        let model = self.model.borrow();
        matches!(&model.path[..], [library] if library.next == Some(0) && !library.loading)
    }

    /// The client opens only what it has listed since the policy that it applies now, so the library
    /// on screen is read anew.
    fn read_library_anew(&self) {
        let deep = {
            let mut model = self.model.borrow_mut();
            let deep = model.path.len() > 1;
            let Some(library) = model.path.first_mut() else {
                return;
            };
            if !deep && library.next == Some(0) && library.loading {
                return; // it was asked for after the policy
            }
            library.entries.clear();
            library.partial.clear();
            library.reload_folder = false;
            library.next = Some(0);
            library.loading = false;
            model.path.truncate(1);
            deep
        };
        if deep {
            self.uncover_filter();
        }
        self.sync_toolbar();
        self.load_more();
    }

    /// Open a collection by id: "" is the overview, [`COMPUTER_ID`] is this computer.
    fn open_root(&self, id: &str) {
        self.pending_collection.take(); // this choice is the later one
        if id == COMPUTER_ID {
            self.set_notice(None);
            self.epoch.set(self.epoch.get() + 1);
            self.leave_page();
            self.showing_computer.set(true);
            {
                let mut model = self.model.borrow_mut();
                model.drop_found();
                model.path.clear();
            }
            self.show_filter("");
            self.browse_stack.set_visible_child_name("computer");
            self.render_collections();
            return;
        }
        if id.is_empty() {
            self.set_notice(None);
            self.leave_page();
            self.showing_computer.set(false);
            self.browse_stack.set_visible_child_name("grid");
            self.show_filter("");
            self.show_overview();
            self.render_collections();
            self.go_to_place(true);
            return;
        }
        let root = self
            .model
            .borrow()
            .roots
            .iter()
            .find(|root| root["id"] == id)
            .cloned();
        let Some(root) = root else { return };
        self.enter_library(&root);
    }

    fn show_overview(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.model.borrow_mut().path.clear();
        self.show_loading();
        self.render_grid();
        self.load_shelves();
    }

    fn new_shelf_turn(&self) -> u64 {
        self.shelf_turn.set(self.shelf_turn.get() + 1);
        self.shelf_turn.get()
    }

    /// Ask for everything on the overview page and Home's rail. What the server knows comes
    /// first and the places kept on this computer after it, so a long history holds up nothing.
    fn load_shelves(&self) {
        let turn = self.new_shelf_turn();
        let private = self.state.borrow().private_session;
        let shelves: &[ShelfReply] = match (private, self.viewing_writable.get()) {
            (true, _) => &[ShelfReply::Fresh, ShelfReply::Recent],
            (false, false) => &[ShelfReply::Resume, ShelfReply::Fresh, ShelfReply::Recent],
            (false, true) => &[
                ShelfReply::Resume,
                ShelfReply::Fresh,
                ShelfReply::Recent,
                ShelfReply::History,
            ],
        };
        // The client reads the folders beside the shelves, so it mostly knows the hidden ones
        // before the second shelf is there. The answer comes at once and says nothing yet.
        self.follow_folders(turn, false);
        for &shelf in shelves {
            self.load_shelf(turn, shelf);
        }
    }

    fn load_shelf(&self, turn: u64, shelf: ShelfReply) {
        self.send(shelf.request(), move |me, reply| {
            if me.shelf_turn.get() != turn {
                return;
            }
            if let Some(error) = reply["error"].as_str() {
                if me.content.visible_child_name().as_deref() == Some("browse") {
                    me.set_notice(Some(error));
                }
            } else {
                me.take_shelf(turn, &reply);
            }
            if shelf == ShelfReply::Recent {
                me.recent_again(turn, &reply);
                if reply["error"].is_null() {
                    me.read_libraries_ahead();
                }
            } else if reply["error"].is_string() && reply["expired"] != true {
                let me = Rc::downgrade(me);
                glib::timeout_add_local_once(ASK_AGAIN, move || {
                    if let Some(me) = me.upgrade().filter(|me| me.shelf_turn.get() == turn) {
                        me.load_shelf(turn, shelf);
                    }
                });
            }
        });
    }

    /// The server did not list its newest titles, or a part of them. Those that are shown stay, and it
    /// is asked again.
    fn recent_again(&self, turn: u64, reply: &Value) {
        let failed = reply["error"].is_string() && reply["expired"] != true;
        let owed = failed || reply["filmsMissing"] == true;
        self.recent_owed.set(owed);
        if !owed {
            return;
        }
        let me = self.me.borrow().clone();
        glib::timeout_add_local_once(ASK_AGAIN, move || {
            if let Some(me) = me.upgrade().filter(|me| me.shelf_turn.get() == turn) {
                me.ask_owed_recent();
            }
        });
    }

    /// Ask for the newest titles when they did not come, or were taken away with a library.
    fn ask_owed_recent(&self) {
        if !self.recent_owed.take() {
            return;
        }
        let turn = self.shelf_turn.get();
        self.send(ShelfReply::Recent.request(), move |me, reply| {
            if me.shelf_turn.get() != turn {
                return;
            }
            if reply["error"].is_null() {
                me.take_shelf(turn, &reply);
            }
            me.recent_again(turn, &reply);
        });
    }

    /// Take the titles of hidden folders off the shelves once the client knows these folders. It
    /// does not wait for them itself. Each answer has all of Home, so one that comes too late loses
    /// nothing. An open search is sent again when other folders hide than before.
    fn follow_folders(&self, turn: u64, retry: bool) {
        self.send(
            json!({"action":"folders","retry":retry}),
            move |me, reply| {
                if me.shelf_turn.get() != turn || reply["expired"] == true {
                    return;
                }
                let failed = reply["error"].is_string();
                let set = reply["hiddenSet"]
                    .as_u64()
                    .unwrap_or_else(|| me.model.borrow().hidden_set);
                let status = match (set, reply["folders"].as_str()) {
                    (0, _) if failed => Some(RETRY_FOLDERS),
                    (0, Some("loading")) => Some(LOADING_FOLDERS),
                    (0, Some("later")) => Some(RETRY_FOLDERS),
                    _ => None,
                };
                let changed =
                    std::mem::replace(&mut me.model.borrow_mut().folder_status, status) != status;
                if reply["home"].is_object() {
                    me.take_shelf(turn, &reply);
                } else if changed {
                    me.shelves_changed();
                }
                if changed && me.model.borrow().path.is_empty() {
                    me.show_loading();
                    me.render_grid();
                }
                let before = std::mem::replace(&mut me.model.borrow_mut().hidden_set, set);
                if before != set {
                    me.model.borrow_mut().kept.clear();
                    me.load_shelf(turn, ShelfReply::Fresh);
                    // What was found can be in a folder that hides now, also by the first list.
                    let found = me.model.borrow_mut().drop_found().is_some();
                    if found {
                        me.render_changes();
                    }
                    me.search_again();
                }
                if reply["refill"] == true {
                    me.send(ShelfReply::Recent.request(), move |me, reply| {
                        if reply["error"].is_null() {
                            me.take_shelf(turn, &reply);
                        }
                    });
                }
                let wait = match reply["folders"].as_str() {
                    _ if failed => Duration::from_secs(30),
                    Some("loading") => FOLDERS_POLL,
                    Some("later") => Duration::from_secs(reply["again"].as_u64().unwrap_or(600)),
                    _ => return,
                };
                let me = Rc::downgrade(me);
                glib::timeout_add_local_once(wait, move || {
                    if let Some(me) = me.upgrade().filter(|me| me.shelf_turn.get() == turn) {
                        me.follow_folders(turn, false);
                    }
                });
            },
        );
    }

    /// A place was saved or forgotten: list what can be continued now. The shelves stay as
    /// they are when that fails.
    fn refresh_continuing(&self) {
        if self.model.borrow().user.is_none()
            || !self.viewing_writable.get()
            || self.state.borrow().private_session
        {
            return;
        }
        let turn = self.shelf_turn.get();
        self.send(ShelfReply::History.request(), move |me, reply| {
            if reply["error"].is_null() {
                me.take_shelf(turn, &reply);
            }
        });
    }

    fn take_shelf(&self, turn: u64, reply: &Value) {
        if self.shelf_turn.get() != turn {
            return;
        }
        let renewed = {
            let mut model = self.model.borrow_mut();
            let (before, covers) = (model.listed(), model.covers());
            model.shelves.take_reply(reply);
            model.forget_covers(before);
            model.renew_covers(&covers)
        };
        self.fetch_artwork(renewed);
        self.shelves_changed();
    }

    /// Show the shelves as they are now. What did not change is not drawn again.
    fn shelves_changed(&self) {
        let private = self.state.borrow().private_session;
        let (overview, home, artwork, bare) = {
            let mut model = self.model.borrow_mut();
            let shelves = model.shelves.overview(private);
            let rows = shelves.iter().flat_map(|shelf| &shelf.rows);
            let overview: Vec<Value> = rows.cloned().collect();
            let home = model.shelves.home(private);
            let artwork: Vec<String> = home
                .iter()
                .filter_map(|movie| movie.cover.clone())
                .collect();
            let bare: Vec<String> = home
                .iter()
                .filter(|movie| movie.cover.is_none())
                .map(|movie| movie.id.clone())
                .collect();
            // A library of films or shows leads with what was begun, too.
            let begun = matches!(&model.path[..], [library] if model.is_shelved(&library.root));
            let overview_changed = begun || model.overview_shelves != shelves;
            model.overview_shelves = shelves;
            let home_changed = model.home_movies != home;
            model.overview = overview;
            model.home_movies = home;
            (
                overview_changed && (begun || model.path.is_empty()),
                home_changed,
                artwork,
                bare,
            )
        };
        if overview {
            self.render_changes();
        }
        if home {
            self.fetch_artwork(artwork);
            self.make_stills(bare);
            self.notify_home_movies();
        }
    }

    fn notify_home_movies(&self) {
        let handler = self.on_home_movies.borrow().clone();
        if let Some(handler) = handler {
            // Home asks for a backdrop from inside this call: no borrow of the model may be
            // held across it, or that request panics and the Movies rail is never built.
            let (movies, textures) = {
                let model = self.model.borrow();
                (model.home_movies.clone(), model.textures.clone())
            };
            handler(&movies, &textures);
        }
    }

    /// The viewer asks for the next page.
    fn click_more(&self) {
        if self.model.borrow().path.is_empty() {
            self.follow_folders(self.new_shelf_turn(), true);
            return;
        }
        let root = self.model.borrow().path.last().map(|f| f.root.clone());
        if !root.is_some_and(|root| self.policy_goes_first(&root)) {
            self.load_more();
        }
    }

    fn load_more(&self) {
        self.read_folder_page(None);
    }

    fn read_folder_page(&self, mut retry: Option<u64>) {
        let (request, id, offset) = {
            let mut model = self.model.borrow_mut();
            let Some(folder) = model.path.last_mut().filter(|folder| !folder.loading) else {
                return;
            };
            if folder.reload_folder
                && retry.is_some_and(|offset| folder.partial.contains_key(&offset))
            {
                folder.entries.clear();
                folder.partial.clear();
                folder.reload_folder = false;
                folder.next = Some(0);
                retry = None;
            }
            let Some(offset) = retry.or(folder.next) else {
                return;
            };
            if retry.is_some() && !folder.partial.contains_key(&offset) {
                return;
            }
            if retry.is_none() && offset > 0 {
                if folder.since == Some(UNKNOWN) {
                    // The client goes on elsewhere than these rows end.
                    let again = json!({"root":folder.root, "parent":folder.id});
                    drop(model);
                    self.read_behind(&again);
                    return;
                }
                if !self.may_read_page() {
                    return;
                }
            }
            let mut request = json!({
                "action":"children","root":folder.root,"parent":folder.id,"offset":offset,
            });
            if retry.is_some() {
                request["retry"] = true.into();
            }
            if folder.music {
                request["music"] = Value::Bool(true);
            }
            folder.loading = true;
            (request, folder.id.clone(), offset)
        };
        self.show_loading();
        if offset == 0 || !self.model.borrow().filtering_pages() {
            self.render_grid();
        }
        let hidings = self.hidings.get();
        self.send(request, move |me, reply| {
            if me.hidings.get() != hidings {
                return; // it may list what is hidden now
            }
            if reply["accessDenied"] == true {
                me.withdraw(&reply); // also when the viewer is elsewhere by now
                return;
            }
            // The page belongs to its folder, also when the viewer has opened something inside it.
            let (on_screen, more_rows) = {
                let mut model = me.model.borrow_mut();
                let depth = model.path.iter().position(|folder| {
                    folder.id == id
                        && if retry.is_some() {
                            folder.partial.contains_key(&offset)
                        } else {
                            folder.next == Some(offset)
                        }
                });
                let Some(depth) = depth else {
                    return;
                };
                let on_screen = depth + 1 == model.path.len();
                let shelved = depth == 0 && model.is_shelved(&model.path[0].root);
                let folder = &mut model.path[depth];
                folder.loading = false;
                if reply["error"].is_null() {
                    let entries = reply["entries"].as_array().cloned().unwrap_or_default();
                    folder.partial.remove(&offset);
                    if let Some(why) = reply["missing"].as_str() {
                        folder.reload_folder |= reply["reloadFolder"] == true;
                        folder.partial.insert(offset, why.to_owned());
                    }
                    if retry.is_none() {
                        folder.since = reply["news"].as_u64();
                        folder.filter_locally = reply["filterLocally"] == true;
                        folder.next = reply["nextOffset"].as_u64().filter(|next| *next > offset);
                    }
                    for node in entries {
                        if node["kind"] == "BoxSet"
                            && folder.entries.iter().any(|row| row["id"] == node["id"])
                        {
                            continue;
                        }
                        if retry.is_some() {
                            let Some(index) = node["folderIndex"].as_u64() else {
                                continue;
                            };
                            let at = folder
                                .entries
                                .partition_point(|row| row["folderIndex"].as_u64() < Some(index));
                            folder.entries.insert(at, node);
                        } else {
                            folder.entries.push(node);
                        }
                    }
                }
                // An album and a folder of videos are queued whole.
                // So is a library that is laid out in shelves.
                let more_rows = (depth > 0 || shelved)
                    && retry.is_none()
                    && reply["error"].is_null()
                    && folder.next.is_some_and(|next| {
                        folder.music && depth > 0
                            || next
                                < if depth > 0 {
                                    FOLDER_READ_AHEAD
                                } else {
                                    SHELVED_ROWS
                                }
                    });
                (on_screen, more_rows)
            };
            if reply["expired"] == true {
                me.model.borrow_mut().path.clear();
                me.show_filter("");
                me.set_notice(Some(
                    reply["error"]
                        .as_str()
                        .unwrap_or("This library is no longer available."),
                ));
                me.show_loading();
                me.render_grid();
                return;
            }
            me.read_stale(&id);
            if offset == 0 && reply["error"].is_null() {
                if me.closed_libraries.borrow_mut().remove(&id) {
                    me.load_shelves();
                } else {
                    me.ask_owed_recent();
                }
            }
            if !on_screen {
                return;
            }
            me.show_loading();
            if let Some(error) = reply["error"].as_str() {
                let policy = me.policy_error.borrow();
                me.status.set_text(policy.as_deref().unwrap_or(error));
                me.status.set_visible(true);
                return;
            }
            if me.open_pending_inside() {
                return;
            }
            if more_rows && !me.model.borrow().filtering_pages() {
                me.load_more();
                return;
            }
            me.render_grid();
        });
    }

    /// When the server refused a folder: the client has closed it, and with it what only that folder
    /// led to. None of that is named anywhere from now on. The rest stays, and what is gone comes
    /// back once its library is read again.
    fn withdraw(&self, reply: &Value) {
        let folders = reply["closed"].as_array().into_iter().flatten();
        let closed: HashSet<(&str, &str)> = folders
            .filter_map(|folder| Some((folder["root"].as_str()?, folder["id"].as_str()?)))
            .collect();
        if closed.is_empty() {
            return;
        }
        let gone = |root: &str, id: &str| closed.contains(&(root, id));
        let (left_page, page_changed, albums_changed) = {
            let mut model = self.model.borrow_mut();
            let model = &mut *model;
            model.kept.clear();
            let depth = model.path.iter().position(|f| gone(&f.root, &f.id));
            let left = model.path.split_off(depth.unwrap_or(model.path.len()));
            let mut page_changed = false;
            for folder in &mut model.path {
                let (root, before) = (&folder.root, folder.entries.len());
                let entries = &mut folder.entries;
                entries.retain(|row| !row["id"].as_str().is_some_and(|id| gone(root, id)));
                page_changed |= entries.len() != before;
            }
            page_changed |= model.found.take().is_some();
            let mut albums_changed = false;
            model.music_albums.retain_mut(|album| {
                album.other_roots.retain(|root| !gone(root, &album.id));
                if !gone(&album.root_id, &album.id) {
                    return true;
                }
                albums_changed = true;
                let Some(root) = album.other_roots.pop() else {
                    return false;
                };
                album.root_id = root;
                true
            });
            // The client gives no cover of a closed folder. It is asked for again when that is listed
            // again.
            let listed = model.listed();
            model.artwork_queue.retain(|id| listed.contains(id));
            model.still_queue.retain(|id| listed.contains(id));
            let waits: HashSet<_> = model
                .artwork_queue
                .iter()
                .chain(&model.still_queue)
                .collect();
            let textures = &model.textures;
            model
                .requested_art
                .retain(|id| textures.contains_key(id) || waits.contains(id));
            for root in model.roots.iter().filter(|root| is_music_collection(root)) {
                let id = root["id"].as_str().unwrap_or_default();
                if closed.iter().any(|(library, _)| *library == id) {
                    self.albums_did_not_come(id.to_owned());
                }
            }
            (!left.is_empty(), page_changed, albums_changed)
        };
        if left_page {
            self.epoch.set(self.epoch.get() + 1);
            self.close_panel(false);
            let error = reply["error"].as_str();
            self.set_notice(Some(
                error.unwrap_or("This library is no longer available."),
            ));
            self.uncover_filter();
            self.render_collections();
        }
        if left_page || page_changed {
            self.show_loading();
            self.render_grid();
        }
        if albums_changed {
            self.notify_music_albums();
        }
        if reply["home"].is_object() {
            let libraries = closed.iter().filter(|(root, id)| root == id);
            let mut closed_libraries = self.closed_libraries.borrow_mut();
            closed_libraries.extend(libraries.map(|(root, _)| (*root).to_owned()));
            drop(closed_libraries);
            // The newest titles of the other libraries come back at once.
            self.take_shelf(self.shelf_turn.get(), reply);
            self.load_shelves();
        }
        self.forget_songs(okp_core::jellyfin::is_withdrawn_song);
        crate::music_lane::withdraw_songs(&self.state);
    }

    /// Say whether a page of the folder on screen is on its way. More of it can be asked for once
    /// that is there.
    fn show_loading(&self) {
        let loading = self.model.borrow().path.last().is_some_and(|f| f.loading);
        if loading {
            self.status.set_text("Loading…");
        }
        self.status.set_visible(loading);
        self.more_button.set_sensitive(!loading);
        self.retry_pages.set_sensitive(!loading);
    }

    /// The page that comes has `text` in its filter. The caller draws the page.
    fn show_filter(&self, text: &str) {
        self.turning_page.set(true);
        self.toolbar.filter.set_text(text);
        if self.narrow.get() {
            self.toolbar.filter_toggle.set_active(!text.is_empty());
        }
        self.turning_page.set(false);
        self.model.borrow_mut().filter = text.to_owned();
    }

    /// What covered the last page of the path is gone: its filter is back, or an empty one.
    fn uncover_filter(&self) {
        let text = {
            let mut model = self.model.borrow_mut();
            let page = model.path.last_mut();
            page.map(|page| std::mem::take(&mut page.filter))
        };
        self.show_filter(&text.unwrap_or_default());
    }

    fn open_folder(&self, entry: &Value) {
        let (Some(id), Some(parent)) = (
            entry["id"].as_str(),
            self.model.borrow().path.last().cloned(),
        ) else {
            return;
        };
        self.set_notice(None); // it was about another one
        if self.policy_goes_first(&parent.root) {
            return;
        }
        let folder = Folder {
            root: parent.root.clone(),
            id: id.to_owned(),
            title: entry_title(entry).to_owned(),
            music: parent.music,
            entries: Vec::new(),
            next: Some(0),
            filter_locally: false,
            partial: Default::default(),
            reload_folder: false,
            loading: false,
            filter: String::new(),
            since: None,
            opened: NEXT_OPENING.fetch_add(1, Ordering::Relaxed),
            stale: false,
        };
        self.epoch.set(self.epoch.get() + 1);
        self.remember_place();
        self.close_panel(false);
        self.forget_pending_inside();
        let text = self.toolbar.filter.text().to_string();
        {
            let mut model = self.model.borrow_mut();
            if let Some(covered) = model.path.last_mut() {
                covered.filter = text;
            }
            model.path.push(folder);
        }
        self.show_filter("");
        self.sync_toolbar();
        self.go_to_place(false);
        self.load_more();
    }

    fn back(&self) {
        self.set_notice(None);
        self.epoch.set(self.epoch.get() + 1);
        if self.returns_to_overview() {
            self.model.borrow_mut().path.truncate(1);
            self.open_root("");
            return;
        }
        self.close_panel(false);
        let empty = {
            let mut model = self.model.borrow_mut();
            model.path.pop();
            model.path.is_empty()
        };
        if empty {
            self.open_root("");
        } else {
            self.uncover_filter();
            self.sync_toolbar();
            self.show_loading();
            self.render_grid();
            self.go_to_place(true);
        }
    }

    fn clear_grid(&self) {
        self.filtered_page.take();
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
    }

    /// Look for the filter deeper than the page on screen, once for each page and text.
    fn search_inside(&self) {
        let (request, turn) = {
            let mut model = self.model.borrow_mut();
            let waits = self.policy_owed.get() || self.showing_computer.get();
            let wanted = model.wanted_search().filter(|_| !waits);
            if let (Some(found), Some((page, query, _))) = (&model.found, &wanted)
                && found.page == *page
                && found.query == *query
            {
                return;
            }
            let before = model.drop_found().and_then(|found| found.error);
            if before.is_some_and(|error| self.status.text() == error) {
                self.status.set_visible(false); // it was about the search before
            }
            let Some((page, query, request)) = wanted else {
                return;
            };
            let turn = self.search_turn.get() + 1;
            self.search_turn.set(turn);
            model.found = Some(Found {
                page,
                query,
                turn,
                rows: Vec::new(),
                searching: true,
                error: None,
            });
            (request, turn)
        };
        let me = self.me.borrow().clone();
        glib::timeout_add_local_once(SEARCH_PAUSE, move || {
            if let Some(me) = me.upgrade()
                && me.model.borrow().searches(turn)
            {
                me.send_search(request, turn);
            }
        });
    }

    /// Search for the same text again.
    fn search_again(&self) {
        let turn = self.search_turn.get() + 1;
        let request = {
            let mut model = self.model.borrow_mut();
            let Some((page, query, request)) = model.wanted_search() else {
                return;
            };
            let same = |found: &&mut Found| found.page == page && found.query == query;
            let Some(found) = model.found.as_mut().filter(same) else {
                return; // the grid starts it
            };
            found.turn = turn;
            request
        };
        self.search_turn.set(turn);
        self.send_search(request, turn);
    }

    fn send_search(&self, request: Value, turn: u64) {
        let me = self.me.borrow().clone();
        let wanted = move || {
            me.upgrade()
                .is_some_and(|me| me.model.borrow().searches(turn))
        };
        self.send_while(request, wanted, move |me, reply| {
            {
                let mut model = me.model.borrow_mut();
                // The page, the text or what may be listed has changed since.
                let Some(found) = model.found.as_mut().filter(|found| found.turn == turn) else {
                    return;
                };
                // Also when it was sent again and failed: a folder may be hidden since.
                let before = found.ids();
                found.searching = false;
                found.error = reply["error"].as_str().map(str::to_owned);
                let rows = reply["items"].as_array().cloned().unwrap_or_default();
                found.rows = rows.into_iter().map(found_entry).collect();
                model.forget_covers(before);
            }
            me.render_changes();
        });
    }

    /// Cards whose rows stay are not drawn anew, so they do not flicker and keep the focus.
    fn render_changes(&self) {
        self.live.patching.set(true);
        self.render_grid();
        self.live.patching.set(false);
    }

    fn render_grid(&self) {
        let read_next = {
            let model = self.model.borrow();
            model.filtering_pages() && model.path.last().is_some_and(|folder| !folder.loading)
        };
        self.search_inside();
        let (mut entries, heading, in_album, in_folder, more, view) = {
            let model = self.model.borrow();
            let (source, heading, in_album, more) = match model.path.last() {
                Some(folder) => (
                    folder.entries.as_slice(),
                    folder.title.clone(),
                    folder.music && model.path.len() > 1,
                    folder.next.is_some(),
                ),
                None => (
                    model.overview.as_slice(),
                    "Overview".to_owned(),
                    false,
                    false,
                ),
            };
            let view = library_view_for(source, model.chosen_views.get(&self.view_key()).copied());
            let found = model.found.as_ref().map_or(&[][..], |found| &found.rows);
            (
                filtered_entries(source, &model.filter, found, model.sort),
                heading,
                in_album,
                !model.path.is_empty(),
                more,
                view,
            )
        };
        // Where a row stands is no part of its card: another one before it changes that.
        for entry in &mut entries {
            if let Some(fields) = entry.as_object_mut() {
                fields.remove("folderIndex");
            }
        }
        let list = !in_album && view == LibraryView::List;
        let shelved = self.render_shelves(list);
        // The text of the filter can arrive after the viewer went to "This computer".
        let laid_out = !in_album && !self.showing_computer.get();
        self.toolbar.show_view(laid_out.then_some(view));
        if list {
            self.grid.add_css_class("is-list");
        } else {
            self.grid.remove_css_class("is-list");
        }
        self.toolbar.crumb_title.set_text(&heading);
        self.toolbar.crumb_title.set_tooltip_text(Some(&heading));
        let folder_status = (!in_folder)
            .then(|| self.model.borrow().folder_status)
            .flatten();
        while let Some(child) = self.retry_pages.first_child() {
            self.retry_pages.remove(&child);
        }
        let incomplete = self.model.borrow().path.last().and_then(|folder| {
            for (&offset, why) in &folder.partial {
                let button = if folder.reload_folder {
                    gtk::Button::with_label("Reload folder")
                } else {
                    gtk::Button::with_label(&format!("Try again from item {}", offset + 1))
                };
                button.set_tooltip_text(Some(why));
                button.add_css_class("okp-library-secondary-btn");
                let me = self.me.borrow().clone();
                let root = folder.root.clone();
                let id = folder.id.clone();
                button.connect_clicked(move |_| {
                    if let Some(me) = me.upgrade()
                        && me
                            .model
                            .borrow()
                            .path
                            .last()
                            .is_some_and(|open| open.root == root && open.id == id)
                        && !me.policy_goes_first(&root)
                    {
                        me.read_folder_page(Some(offset));
                    }
                });
                self.retry_pages.append(&button);
                if folder.reload_folder {
                    break;
                }
            }
            folder
                .partial
                .values()
                .next()
                .filter(|_| !folder.loading)
                .cloned()
        });
        self.retry_pages
            .set_visible(self.retry_pages.first_child().is_some());
        let retry = folder_status == Some(RETRY_FOLDERS);
        self.more_button
            .set_label(if retry { "Try again" } else { "Load more" });
        self.more_button.set_visible(more || retry);
        if in_album || list {
            self.grid.set_min_children_per_line(1);
            self.grid.set_max_children_per_line(1);
            self.grid.set_row_spacing(if list { 2 } else { 4 });
        } else {
            self.grid.set_min_children_per_line(1);
            self.grid.set_max_children_per_line(12);
            self.grid.set_column_spacing(GRID_COLUMN_SPACING);
            self.grid.set_row_spacing(18);
        }
        let search_error = {
            let model = self.model.borrow();
            model.found.as_ref().and_then(|found| found.error.clone())
        };
        let about_filter = {
            let model = self.model.borrow();
            let found = model.found.as_ref();
            (!model.filter.trim().is_empty()).then(|| match &search_error {
                Some(error) => error.clone(),
                None if model.filtering_pages() || found.is_some_and(|found| found.searching) => {
                    SEARCHING.to_owned()
                }
                None => NO_MATCH.to_owned(),
            })
        };
        // The answer of the server replaces "Searching…"; other news of the page stay.
        let replaceable = matches!(self.status.text().as_str(), SEARCHING | NO_MATCH);
        if retry || incomplete.is_some() {
            self.status
                .set_text(incomplete.as_deref().unwrap_or(RETRY_FOLDERS));
            self.status.set_visible(true);
        } else if entries.is_empty() && (replaceable || !self.status.is_visible()) {
            self.status.set_text(if let Some(text) = folder_status {
                text
            } else if let Some(text) = &about_filter {
                text
            } else if in_folder {
                "Nothing here yet."
            } else {
                if self.model.borrow().shelves.fresh_read {
                    "Nothing new in the last 30 days. Pick a library on the left."
                } else {
                    "Loading…"
                }
            });
            self.status.set_visible(true);
        } else if !entries.is_empty()
            && !(self.status.is_visible() && self.status.text() == "Loading…")
        {
            // The rows of the page match, and what is deeper inside is not known.
            if let Some(error) = &search_error {
                self.status.set_text(error);
            }
            self.status.set_visible(search_error.is_some());
        }
        if shelved {
            self.filtered_page.take();
            return;
        }
        let local = {
            let model = self.model.borrow();
            !model.filter.trim().is_empty()
                && model
                    .path
                    .last()
                    .is_some_and(|folder| folder.filter_locally)
        };
        let folder = self.view_key();
        let patching = self.live.patching.get();
        let previous = self.filtered_page.take().and_then(|mut page| {
            if !(local || patching) || page.folder != folder || page.list != list {
                return None;
            }
            if patching {
                self.take_out(&mut page, &entries);
            }
            page.extended_by(&entries).then_some(page)
        });
        if previous.is_none() {
            self.clear_grid();
            self.forget_waiting_stills();
        }
        let mut drawn = previous.iter().flat_map(|page| &page.rows).peekable();
        let mut wanted = Vec::new();
        let mut bare = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if drawn.next_if_eq(&entry).is_some() {
                continue;
            }
            let card = if list {
                self.entry_row(entry)
            } else {
                self.entry_card(entry, in_album)
            };
            self.grid.insert(&card, index as i32);
            wanted.extend(entry_cover(entry).map(str::to_owned));
            bare.extend(entry_without_picture(entry).map(str::to_owned));
        }
        self.filtered_page.replace(Some(FilteredPage {
            folder,
            list,
            rows: entries,
        }));
        self.fetch_artwork(wanted);
        self.make_stills(bare);
        if read_next && !self.policy_owed.get() && !self.showing_computer.get() {
            self.load_more();
        }
    }

    /// Which choice of Grid or List applies here: the open folder, or the overview.
    fn view_key(&self) -> String {
        self.model
            .borrow()
            .path
            .last()
            .map(|folder| folder.id.clone())
            .unwrap_or_else(|| "overview".to_owned())
    }

    /// The user picked Grid or List: remember it for this collection and lay it out again.
    fn choose_view(&self, view: LibraryView) {
        let key = self.view_key();
        self.model.borrow_mut().chosen_views.insert(key, view);
        self.render_grid();
    }

    /// A 56 px row: a small poster or a quiet glyph tile, the title, "year · runtime",
    /// and a slim progress bar when something is part watched.
    fn entry_row(&self, entry: &Value) -> gtk::Widget {
        let action = entry_action(entry, false);
        let (cover_w, cover_h, glyph) = card_cover_size(entry);
        let (thumb_w, thumb_h) = if cover_w == cover_h {
            (42, 42)
        } else {
            (32, 48)
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("okp-library-row-content");

        let thumb = gtk::Overlay::new();
        thumb.add_css_class("okp-library-row-thumb");
        thumb.set_size_request(thumb_w, thumb_h);
        thumb.set_halign(gtk::Align::Center);
        thumb.set_valign(gtk::Align::Center);
        thumb.set_overflow(gtk::Overflow::Hidden);
        let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        slot.set_size_request(56, thumb_h);
        slot.set_valign(gtk::Align::Center);
        slot.append(&thumb);
        let icon = gtk::Image::from_icon_name(glyph);
        icon.add_css_class("okp-library-cover-glyph");
        icon.set_pixel_size(18);
        icon.set_halign(gtk::Align::Center);
        icon.set_valign(gtk::Align::Center);
        thumb.set_child(Some(&icon));
        if let Some(id) = entry_picture(entry) {
            let picture = gtk::Picture::new();
            picture.set_size_request(thumb_w, thumb_h);
            picture.set_content_fit(gtk::ContentFit::Cover);
            picture.set_can_shrink(true);
            picture.set_widget_name(id);
            if let Some(texture) = self.model.borrow().textures.get(id) {
                picture.set_paintable(Some(texture));
                icon.set_visible(false);
            }
            thumb.add_overlay(&picture);
            thumb.set_measure_overlay(&picture, false);
        }
        row.append(&slot);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(Some(entry_title(entry)));
        title.add_css_class("okp-library-row-title");
        title.set_xalign(0.0);
        title.set_width_chars(1);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(if self.narrow.get() { 2 } else { 1 });
        title.set_ellipsize(pango::EllipsizeMode::End);
        crate::home_view::break_without_hyphens(&title);
        text.append(&title);
        let meta = match (&action, library_row_meta(entry)) {
            _ if entry["why"].is_string() => entry["why"].as_str().unwrap_or("").to_owned(),
            (EntryAction::Open, meta) if meta.is_empty() => folder_caption(entry),
            (_, meta) => meta,
        };
        if !meta.is_empty() {
            let meta_label = gtk::Label::new(Some(&meta));
            meta_label.add_css_class("okp-library-row-meta");
            meta_label.set_xalign(0.0);
            text.append(&meta_label);
        }
        row.append(&text);

        if let Some(frac) = entry_progress(entry) {
            let progress = gtk::ProgressBar::new();
            progress.add_css_class("okp-library-row-progress");
            progress.set_fraction(frac);
            progress.set_valign(gtk::Align::Center);
            progress.set_halign(gtk::Align::End);
            progress.set_hexpand(false);
            row.append(&progress);
        }

        let button = gtk::Button::new();
        button.add_css_class("okp-library-row");
        button.set_has_frame(false);
        button.set_hexpand(true);
        button.set_child(Some(&row));
        button.set_tooltip_text(Some(entry_title(entry)));
        if action == EntryAction::None {
            button.set_sensitive(false);
        }
        self.connect_entry(&button, entry.clone(), action);
        let Some(resume) = self.resume_button(entry) else {
            return button.upcast();
        };
        resume.set_valign(gtk::Align::Center);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        line.append(&button);
        line.append(&resume);
        line.upcast()
    }

    fn entry_card(&self, entry: &Value, in_album: bool) -> gtk::Widget {
        let action = entry_action(entry, in_album);
        if in_album {
            // Songs: a track row, number, title and duration.
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let number = gtk::Label::new(Some(
                &entry["number"]
                    .as_u64()
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
            ));
            number.add_css_class("okp-music-track-number");
            row.append(&number);
            let title = gtk::Label::new(Some(entry_title(entry)));
            title.add_css_class("okp-music-track-title");
            title.set_tooltip_text(Some(entry_title(entry)));
            title.set_xalign(0.0);
            title.set_hexpand(true);
            title.set_ellipsize(pango::EllipsizeMode::End);
            row.append(&title);
            if let Some(seconds) = entry["duration"].as_f64() {
                let total = seconds.max(0.0) as u64;
                let duration = gtk::Label::new(Some(&format!("{}:{:02}", total / 60, total % 60)));
                duration.add_css_class("okp-music-track-duration");
                row.append(&duration);
            }
            let button = gtk::Button::new();
            button.add_css_class("okp-music-track");
            button.set_has_frame(false);
            button.set_hexpand(true);
            button.set_child(Some(&row));
            self.connect_entry(&button, entry.clone(), action);
            return button.upcast();
        }
        let (cover_w, cover_h, _) = card_cover_size(entry);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("okp-music-card");
        column.set_size_request(cover_w, -1);
        column.set_halign(gtk::Align::Start);
        column.set_valign(gtk::Align::Start);
        let cover_overlay = self.entry_cover_widget(entry, cover_w, cover_h);
        column.append(&cover_overlay);
        // Two lines before an ellipsis; a name without spaces breaks between characters.
        let title = gtk::Label::new(Some(entry_title(entry)));
        title.add_css_class("okp-music-card-title");
        title.add_css_class("okp-library-card-title");
        title.set_xalign(0.0);
        title.set_width_chars(1);
        title.set_max_width_chars(1);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        title.set_ellipsize(pango::EllipsizeMode::End);
        crate::home_view::break_without_hyphens(&title);
        column.append(&title);
        let byline = match (&action, entry_year(entry)) {
            _ if entry["why"].is_string() => entry["why"].as_str().unwrap_or("").to_owned(),
            (_, _) if entry["artists"].is_array() => entry["artists"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            (EntryAction::Open, _) => folder_caption(entry),
            (EntryAction::Photo, _) => "Photo".to_owned(),
            _ if entry["episodeLabel"].is_string() => {
                entry["episodeLabel"].as_str().unwrap_or("").to_owned()
            }
            (_, Some(year)) => year.to_string(),
            _ => String::new(),
        };
        if !byline.is_empty() {
            let byline_label = gtk::Label::new(Some(&byline));
            byline_label.add_css_class("okp-music-card-byline");
            byline_label.set_xalign(0.0);
            byline_label.set_width_chars(1);
            byline_label.set_max_width_chars(1);
            byline_label.set_ellipsize(pango::EllipsizeMode::End);
            column.append(&byline_label);
        }
        let button = gtk::Button::new();
        button.add_css_class("okp-music-card-button");
        button.set_has_frame(false);
        button.set_halign(gtk::Align::Start);
        button.set_valign(gtk::Align::Start);
        button.set_hexpand(false);
        button.set_child(Some(&column));
        button.set_tooltip_text(Some(entry_title(entry)));
        if action == EntryAction::None {
            button.set_sensitive(false);
        }
        self.connect_entry(&button, entry.clone(), action);
        let Some(resume) = self.resume_button(entry) else {
            return button.upcast();
        };
        // On the cover, whose size does not depend on the length of the name.
        resume.set_halign(gtk::Align::Start);
        resume.set_valign(gtk::Align::Start);
        resume.set_margin_start(cover_w - 42);
        resume.set_margin_top(cover_h - 52);
        let card = gtk::Overlay::new();
        card.set_halign(gtk::Align::Start);
        card.set_valign(gtk::Align::Start);
        card.set_child(Some(&button));
        card.add_overlay(&resume);
        card.upcast()
    }

    /// The cover of a card, with a bar for what was watched of it.
    fn entry_cover_widget(&self, entry: &Value, cover_w: i32, cover_h: i32) -> gtk::Overlay {
        let (_, _, placeholder_icon_name) = card_cover_size(entry);
        let cover_overlay = gtk::Overlay::new();
        cover_overlay.add_css_class("okp-library-cover");
        cover_overlay.set_size_request(cover_w, cover_h);
        cover_overlay.set_halign(gtk::Align::Start);
        cover_overlay.set_valign(gtk::Align::Start);
        cover_overlay.set_hexpand(false);
        cover_overlay.set_vexpand(false);
        cover_overlay.set_overflow(gtk::Overflow::Hidden);
        // No poster (yet, or at all): a quiet tile of the same size with a glyph for the
        // kind of item, never initials that read as a picture.
        let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        placeholder.add_css_class("okp-library-cover-placeholder");
        placeholder.set_size_request(cover_w, cover_h);
        let ph_icon = gtk::Image::from_icon_name(placeholder_icon_name);
        ph_icon.add_css_class("okp-library-cover-glyph");
        ph_icon.set_pixel_size(28);
        ph_icon.set_halign(gtk::Align::Center);
        ph_icon.set_valign(gtk::Align::Center);
        ph_icon.set_vexpand(true);
        placeholder.append(&ph_icon);
        cover_overlay.set_child(Some(&placeholder));
        let cover = gtk::Picture::new();
        cover.set_size_request(cover_w, cover_h);
        cover.set_content_fit(gtk::ContentFit::Cover);
        cover.set_can_shrink(true);
        if let Some(id) = entry_picture(entry) {
            cover.set_widget_name(id);
            if let Some(texture) = self.model.borrow().textures.get(id) {
                cover.set_paintable(Some(texture));
                ph_icon.set_visible(false);
            }
        }
        cover_overlay.add_overlay(&cover);
        cover_overlay.set_measure_overlay(&cover, false);
        let pos = entry["video"]["position"]
            .as_f64()
            .or_else(|| entry["position"].as_f64());
        let dur = entry["video"]["duration"]
            .as_f64()
            .or_else(|| entry["duration"].as_f64());
        if let (Some(pos), Some(dur)) = (pos, dur)
            && dur > 0.0
            && pos > 1.0
        {
            let frac = pos / dur;
            if (0.01..0.96).contains(&frac) {
                let vignette = gtk::Box::new(gtk::Orientation::Vertical, 0);
                vignette.add_css_class("okp-poster-bottom-vignette");
                vignette.set_hexpand(true);
                vignette.set_vexpand(true);
                vignette.set_can_target(false);
                cover_overlay.add_overlay(&vignette);
                cover_overlay.set_measure_overlay(&vignette, false);

                let prog = gtk::ProgressBar::new();
                prog.add_css_class("okp-recent-progress");
                prog.set_size_request(cover_w - 12, -1);
                prog.set_fraction(frac.clamp(0.02, 0.96));
                prog.set_valign(gtk::Align::End);
                prog.set_halign(gtk::Align::Fill);
                prog.set_margin_start(6);
                prog.set_margin_end(6);
                prog.set_margin_bottom(6);
                cover_overlay.add_overlay(&prog);
                cover_overlay.set_measure_overlay(&prog, false);
            }
        }
        cover_overlay
    }

    fn connect_entry(&self, button: &gtk::Button, entry: Value, action: EntryAction) {
        // Keep GTK's ScrolledWindow from jumping a partially visible poster
        // out from under the pointer on mouse-down before `clicked` fires.
        button.set_focus_on_click(false);
        let me = self.me.borrow().clone();
        let resume_at = entry_place(&entry);
        if let EntryAction::Video(id) = &action {
            self.mark_chosen(button, id);
        }
        button.connect_clicked(move |button| {
            let Some(me) = me.upgrade() else { return };
            match &action {
                EntryAction::Open => match entry["library"].as_str() {
                    // On the overview: it opens from its library.
                    Some(library) => {
                        me.open_inside(library, entry["id"].as_str().unwrap_or_default());
                    }
                    None => me.open_folder(&entry),
                },
                EntryAction::Video(id) => {
                    me.choose_card(button);
                    me.open_details(entry.clone(), id.clone(), resume_at);
                }
                EntryAction::Song => me.play_song(&entry),
                EntryAction::Photo => me.open_photo(&entry),
                EntryAction::None => {}
            }
        });
    }

    fn open_details(&self, entry: Value, id: String, resume_at: f64) {
        self.pending_collection.take(); // this choice is the later one
        self.set_notice(None);
        while let Some(child) = self.details_box.first_child() {
            self.details_box.remove(&child);
        }
        let epoch = self.epoch.get().wrapping_add(1);
        self.epoch.set(epoch);
        self.show_panel(&id);

        let back_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        back_row.set_halign(gtk::Align::End);
        let back_btn = gtk::Button::from_icon_name("okp-window-close-symbolic");
        back_btn.add_css_class("okp-library-icon-btn");
        back_btn.set_has_frame(false);
        back_btn.set_tooltip_text(Some("Close (Esc)"));
        let me_back = self.me.borrow().clone();
        back_btn.connect_clicked(move |_| {
            if let Some(me) = me_back.upgrade() {
                me.close_panel(true);
            }
        });
        back_row.append(&back_btn);
        self.details_box.append(&back_row);

        let hero = gtk::Box::new(gtk::Orientation::Vertical, 14);
        hero.add_css_class("okp-library-details-hero");
        let bare = entry_without_picture(&entry);
        // A frame of the video is shown whole; a cover has the shape of the cards.
        let (cover_w, cover_h) = if bare.is_some() {
            (332, 187)
        } else {
            (154, 231)
        };
        let poster = gtk::Picture::new();
        poster.set_size_request(cover_w, cover_h);
        poster.set_content_fit(gtk::ContentFit::Cover);
        poster.set_can_shrink(true);
        let entry_id = entry_cover(&entry).unwrap_or(&id);
        poster.set_widget_name(entry_id);
        let poster_tex = {
            let model = self.model.borrow();
            model
                .textures
                .get(entry_id)
                .or_else(|| model.textures.get(&id))
                .cloned()
        };
        poster.set_paintable(poster_tex.as_ref());
        if poster_tex.is_some() && bare.is_none() {
            poster.add_css_class("okp-library-cover");
            poster.set_valign(gtk::Align::Start);
            poster.set_halign(gtk::Align::Start);
            hero.append(&poster);
        } else {
            // Until the picture is there, or when there is none: the tile and glyph of the cards.
            let cover = gtk::Overlay::new();
            cover.add_css_class("okp-library-cover");
            cover.set_size_request(cover_w, cover_h);
            cover.set_overflow(gtk::Overflow::Hidden);
            cover.set_valign(gtk::Align::Start);
            cover.set_halign(gtk::Align::Start);
            let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 0);
            placeholder.add_css_class("okp-library-cover-placeholder");
            let glyph = gtk::Image::from_icon_name("okp-video-x-generic-symbolic");
            glyph.add_css_class("okp-library-cover-glyph");
            glyph.set_pixel_size(40);
            glyph.set_vexpand(true);
            glyph.set_visible(poster_tex.is_none());
            placeholder.append(&glyph);
            cover.set_child(Some(&placeholder));
            cover.add_overlay(&poster);
            cover.set_measure_overlay(&poster, false);
            hero.append(&cover);
            if let Some(id) = bare.filter(|_| poster_tex.is_none()) {
                self.make_still_first(id);
            }
        }

        let info = gtk::Box::new(gtk::Orientation::Vertical, 10);
        info.set_hexpand(true);
        info.set_valign(gtk::Align::Start);
        let title = gtk::Label::new(Some(entry_title(&entry)));
        title.add_css_class("okp-library-details-title");
        title.set_xalign(0.0);
        title.set_wrap(true);
        title.set_selectable(true);
        info.append(&title);

        let mut meta_parts = Vec::new();
        if let Some(label) = entry["episodeLabel"].as_str() {
            meta_parts.push(label.to_owned());
            meta_parts.extend(entry["video"]["title"].as_str().map(str::to_owned));
        }
        if let Some(year) = entry_year(&entry) {
            meta_parts.push(year.to_string());
        }
        if let Some(dur) = entry["video"]["duration"]
            .as_f64()
            .or_else(|| entry["duration"].as_f64())
            .filter(|d| *d > 0.0)
        {
            let mins = (dur / 60.0).round() as u64;
            if mins >= 60 {
                meta_parts.push(format!("{}h {}m", mins / 60, mins % 60));
            } else if mins > 0 {
                meta_parts.push(format!("{mins}m"));
            }
        }
        let meta_label = gtk::Label::new(Some(&meta_parts.join("  ·  ")));
        meta_label.add_css_class("okp-library-row-meta");
        meta_label.set_xalign(0.0);
        meta_label.set_wrap(true);
        meta_label.set_visible(!meta_parts.is_empty());
        info.append(&meta_label);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let play_text = if resume_at > 1.0 {
            format!(
                "Resume  {}",
                okp_core::music_library::format_clock(resume_at)
            )
        } else {
            "Play".to_owned()
        };
        let play_btn = gtk::Button::with_label(&play_text);
        play_btn.add_css_class("okp-library-primary-btn");
        play_btn.set_has_frame(false);
        {
            let me_play = self.me.borrow().clone();
            let vid = id.clone();
            play_btn.connect_clicked(move |_| {
                if let Some(me) = me_play.upgrade() {
                    me.open_from_folder(vid.clone(), VideoStart::Resume(resume_at));
                }
            });
        }
        actions.append(&play_btn);
        if resume_at > 1.0 {
            let restart_btn = gtk::Button::with_label("Play from beginning");
            restart_btn.add_css_class("okp-library-secondary-btn");
            restart_btn.set_has_frame(false);
            let me_restart = self.me.borrow().clone();
            let vid = id.clone();
            restart_btn.connect_clicked(move |_| {
                if let Some(me) = me_restart.upgrade() {
                    me.open_from_folder(vid.clone(), VideoStart::Beginning);
                }
            });
            actions.append(&restart_btn);
        }
        info.append(&actions);
        if let Some(relatives) = self.panel_relatives(&entry) {
            info.append(&relatives);
        }

        let overview_text = entry["overview"]
            .as_str()
            .or_else(|| entry["video"]["overview"].as_str())
            .unwrap_or("")
            .trim();
        if !overview_text.is_empty() {
            let overview = gtk::Label::new(Some(overview_text));
            overview.add_css_class("okp-library-details-overview");
            overview.set_xalign(0.0);
            overview.set_wrap(true);
            overview.set_selectable(true);
            overview.set_max_width_chars(78);
            info.append(&overview);
        }

        let extra_box = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let loading_lbl = gtk::Label::new(Some("Loading cast, ratings and chapters…"));
        loading_lbl.add_css_class("okp-library-row-meta");
        loading_lbl.set_xalign(0.0);
        extra_box.append(&loading_lbl);
        info.append(&extra_box);

        hero.append(&info);
        self.details_box.append(&hero);

        let vid_for_chapters = id.clone();
        let meta_for_reply = meta_label.clone();
        let meta_base = meta_parts;
        self.send(json!({"action":"details","id":id}), move |me, reply| {
            if me.epoch.get() != epoch {
                return;
            }
            while let Some(child) = extra_box.first_child() {
                extra_box.remove(&child);
            }
            let Some(details) = reply.get("details").filter(|v| v.is_object()) else {
                return;
            };
            let mut full_meta = meta_base.clone();
            if let Some(cert) = details["certificate"].as_str().filter(|s| !s.is_empty()) {
                full_meta.push(cert.to_owned());
            }
            if let Some(score) = details["community"].as_f64() {
                full_meta.push(format!("★ {:.1}", score));
            }
            if let Some(critic) = details["critic"].as_f64() {
                full_meta.push(format!("Critics {:.0}%", critic));
            }
            if let Some(dir) = details["director"].as_str().filter(|s| !s.is_empty()) {
                full_meta.push(format!("Director: {dir}"));
            }
            if !full_meta.is_empty() {
                meta_for_reply.set_text(&full_meta.join("  ·  "));
                meta_for_reply.set_visible(true);
            }

            if let Some(links) = details["links"].as_array().filter(|a| !a.is_empty()) {
                let link_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                for link in links {
                    if let (Some(name), Some(url)) = (link["name"].as_str(), link["url"].as_str()) {
                        let btn = gtk::LinkButton::with_label(url, name);
                        btn.add_css_class("okp-library-secondary-btn");
                        link_row.append(&btn);
                    }
                }
                extra_box.append(&link_row);
            }

            let detail_key = details["key"].as_str().map(str::to_owned);
            if let Some(cast) = details["cast"].as_array().filter(|a| !a.is_empty()) {
                let hdr = gtk::Label::new(Some("Cast"));
                hdr.add_css_class("okp-library-details-section");
                hdr.set_xalign(0.0);
                extra_box.append(&hdr);

                let flow = gtk::FlowBox::new();
                flow.set_selection_mode(gtk::SelectionMode::None);
                flow.set_column_spacing(12);
                flow.set_row_spacing(10);
                flow.set_min_children_per_line(1);
                flow.set_max_children_per_line(6);
                for (idx, actor) in cast.iter().take(12).enumerate() {
                    let name = actor["name"].as_str().unwrap_or("").trim();
                    if name.is_empty() {
                        continue;
                    }
                    let role = actor["role"].as_str().unwrap_or("").trim();
                    let card = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    card.add_css_class("okp-library-cast-card");
                    card.set_size_request(190, -1);
                    let pic = gtk::Picture::new();
                    pic.add_css_class("okp-library-cast-avatar");
                    pic.set_size_request(44, 44);
                    pic.set_content_fit(gtk::ContentFit::Cover);
                    pic.set_can_shrink(true);
                    card.append(&pic);
                    let txt = gtk::Box::new(gtk::Orientation::Vertical, 1);
                    txt.set_valign(gtk::Align::Center);
                    txt.set_hexpand(true);
                    let n_lbl = gtk::Label::new(Some(name));
                    n_lbl.add_css_class("okp-library-row-title");
                    n_lbl.set_xalign(0.0);
                    n_lbl.set_ellipsize(pango::EllipsizeMode::End);
                    txt.append(&n_lbl);
                    if !role.is_empty() {
                        let r_lbl = gtk::Label::new(Some(role));
                        r_lbl.add_css_class("okp-library-row-meta");
                        r_lbl.set_xalign(0.0);
                        r_lbl.set_ellipsize(pango::EllipsizeMode::End);
                        txt.append(&r_lbl);
                    }
                    card.append(&txt);
                    flow.insert(&card, -1);

                    if let Some(key) = detail_key.clone() {
                        let (ptx, prx) = std::sync::mpsc::channel::<Option<String>>();
                        std::thread::spawn(move || {
                            let _ = ptx.send(okp_core::jellyfin::focus_portrait(&key, idx));
                        });
                        let pic_weak = pic.downgrade();
                        glib::timeout_add_local(Duration::from_millis(40), move || {
                            match prx.try_recv() {
                                Ok(Some(encoded)) => {
                                    if let Some(p) = pic_weak.upgrade() {
                                        let bytes = glib::base64_decode(&encoded);
                                        if let Ok(tex) = gdk::Texture::from_bytes(
                                            &glib::Bytes::from_owned(bytes),
                                        ) {
                                            p.set_paintable(Some(&tex));
                                        }
                                    }
                                    glib::ControlFlow::Break
                                }
                                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {
                                    glib::ControlFlow::Continue
                                }
                            }
                        });
                    }
                }
                extra_box.append(&flow);
            }

            if let Some(chapters) = details["chapters"].as_array().filter(|a| !a.is_empty()) {
                let hdr = gtk::Label::new(Some("Chapters"));
                hdr.add_css_class("okp-library-details-section");
                hdr.set_xalign(0.0);
                extra_box.append(&hdr);
                let pictures = detail_key
                    .clone()
                    .filter(|_| details["chapterPictures"] == true);
                let play: Rc<dyn Fn(f64)> = {
                    let me = me.me.borrow().clone();
                    let vid = vid_for_chapters.clone();
                    Rc::new(move |start| {
                        if let Some(me) = me.upgrade() {
                            me.open_from_folder(vid.clone(), VideoStart::Chapter(start));
                        }
                    })
                };
                let shown = &chapters[..chapters.len().min(24)];
                extra_box.append(&match pictures {
                    Some(key) => chapter_cards(shown, key, &play),
                    None => chapter_buttons(shown, &play),
                });
            }
        });
    }

    fn open_photo(&self, entry: &Value) {
        let Some(clicked_id) = entry["id"].as_str().map(str::to_owned) else {
            return;
        };
        let photos: Vec<(String, String)> = {
            let model = self.model.borrow();
            let source = model
                .path
                .last()
                .map(|f| f.entries.as_slice())
                .unwrap_or(&[]);
            arrange_entries(source, &model.filter, model.sort)
                .into_iter()
                .filter(|row| row["kind"] == "Photo")
                .filter_map(|row| {
                    let id = row["id"].as_str()?.to_owned();
                    let title = entry_title(&row).to_owned();
                    Some((id, title))
                })
                .collect()
        };
        let photos = if photos.is_empty() {
            vec![(clicked_id.clone(), entry_title(entry).to_owned())]
        } else {
            photos
        };
        let start_idx = photos
            .iter()
            .position(|(id, _)| id == &clicked_id)
            .unwrap_or(0);

        let win = gtk::Window::builder()
            .title("Photo") // the task bar shows it; the name is in the header
            .default_width(960)
            .default_height(720)
            .modal(false)
            .build();
        let mut windows = self.photo_windows.borrow_mut();
        windows.retain(|window| window.upgrade().is_some());
        windows.push(win.downgrade());
        drop(windows);
        if let Some(parent) = self
            .page
            .root()
            .and_then(|r| r.downcast::<gtk::Window>().ok())
        {
            win.set_transient_for(Some(&parent));
        }

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.set_margin_top(10);
        header.set_margin_bottom(10);
        header.set_margin_start(14);
        header.set_margin_end(14);
        let title_label = gtk::Label::new(Some(&photos[start_idx].1));
        title_label.set_xalign(0.0);
        title_label.set_hexpand(true);
        title_label.set_ellipsize(pango::EllipsizeMode::End);
        header.append(&title_label);
        let counter_label = gtk::Label::new(None);
        counter_label.add_css_class("okp-library-row-meta");
        header.append(&counter_label);
        let prev_btn = gtk::Button::with_label("Previous");
        let next_btn = gtk::Button::with_label("Next");
        let close_btn = gtk::Button::with_label("Close");
        header.append(&prev_btn);
        header.append(&next_btn);
        header.append(&close_btn);
        vbox.append(&header);

        let picture = gtk::Picture::new();
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Contain);
        vbox.append(&picture);
        win.set_child(Some(&vbox));

        let idx = Rc::new(Cell::new(start_idx));
        let photos = Rc::new(photos);
        let me_weak = self.me.borrow().clone();
        let refresh: Rc<dyn Fn()> = {
            let idx = Rc::clone(&idx);
            let photos = Rc::clone(&photos);
            let title_label = title_label.clone();
            let counter_label = counter_label.clone();
            let prev_btn = prev_btn.clone();
            let next_btn = next_btn.clone();
            let picture = picture.clone();
            let me_weak = me_weak.clone();
            Rc::new(move || {
                let i = idx.get();
                let (id, title) = &photos[i];
                title_label.set_text(title);
                counter_label.set_text(&format!("{} / {}", i + 1, photos.len()));
                prev_btn.set_sensitive(i > 0);
                next_btn.set_sensitive(i + 1 < photos.len());
                if let Some(me) = me_weak.upgrade() {
                    if let Some(tex) = me.model.borrow().textures.get(id).cloned() {
                        picture.set_paintable(Some(&tex));
                    } else {
                        picture.set_paintable(gtk::gdk::Paintable::NONE);
                        let pic = picture.clone();
                        let want_id = id.clone();
                        me.send(
                            json!({"action":"artworks","ids":[want_id]}),
                            move |me, reply| {
                                if let Some(encoded) = reply["images"][&want_id].as_str() {
                                    let bytes = glib::base64_decode(encoded);
                                    if let Ok(tex) =
                                        gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
                                    {
                                        me.model
                                            .borrow_mut()
                                            .textures
                                            .insert(want_id.clone(), tex.clone());
                                        pic.set_paintable(Some(&tex));
                                    }
                                }
                            },
                        );
                    }
                }
            })
        };
        refresh();

        {
            let idx = Rc::clone(&idx);
            let refresh = Rc::clone(&refresh);
            prev_btn.connect_clicked(move |_| {
                let i = idx.get();
                if i > 0 {
                    idx.set(i - 1);
                    refresh();
                }
            });
        }
        {
            let idx = Rc::clone(&idx);
            let photos = Rc::clone(&photos);
            let refresh = Rc::clone(&refresh);
            next_btn.connect_clicked(move |_| {
                let i = idx.get();
                if i + 1 < photos.len() {
                    idx.set(i + 1);
                    refresh();
                }
            });
        }
        {
            let win = win.clone();
            close_btn.connect_clicked(move |_| win.close());
        }
        let keys = gtk::EventControllerKey::new();
        {
            let win = win.clone();
            let idx = Rc::clone(&idx);
            let photos = Rc::clone(&photos);
            let refresh = Rc::clone(&refresh);
            keys.connect_key_pressed(move |_, key, _, _| match key {
                gdk::Key::Escape => {
                    win.close();
                    glib::Propagation::Stop
                }
                gdk::Key::Left => {
                    let i = idx.get();
                    if i > 0 {
                        idx.set(i - 1);
                        refresh();
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Right => {
                    let i = idx.get();
                    if i + 1 < photos.len() {
                        idx.set(i + 1);
                        refresh();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
        }
        win.add_controller(keys);
        win.present();
    }

    fn play_video_with_resume(&self, id: String, resume_at: f64) {
        self.open_video(id, None, VideoStart::Resume(resume_at), None);
    }

    /// Chosen on its page in the library: the other videos of its folder are Up Next.
    fn open_from_folder(&self, id: String, start: VideoStart) {
        let folder = {
            let model = self.model.borrow();
            let folder = model.path.last();
            folder.map_or_else(Vec::new, |folder| {
                folder_queue(&folder.entries, &id, model.path.len() > 1, model.sort)
            })
        };
        let film = ChosenVideo {
            id,
            version: None,
            folder,
        };
        self.open_choice(film, start, None);
    }

    fn open_video(
        &self,
        id: String,
        version: Option<String>,
        start: VideoStart,
        phone: Option<PhonePlay>,
    ) {
        let film = ChosenVideo {
            id,
            version,
            folder: Vec::new(),
        };
        self.open_choice(film, start, phone);
    }

    fn open_choice(&self, film: ChosenVideo, start: VideoStart, phone: Option<PhonePlay>) {
        let private = self.state.borrow().private_session;
        let choice = crate::playlist_ops::choose(&self.state);
        if self.pending_collection.take().is_some() {
            self.epoch.set(self.epoch.get() + 1); // the library stays on its page behind the film
        }
        let failure = IncomingQueue::replace(
            &mut self.incoming.borrow_mut(),
            choice,
            MediaLane::Video,
            private,
        );
        self.show_toast(failure.as_deref().unwrap_or("Opening…"));
        self.open_chosen_video(film, start, phone, private, choice);
    }

    /// `private`: it was chosen in a private session. That may be over when the server answers,
    /// and the film is one of that session all the same.
    fn open_chosen_video(
        &self,
        film: ChosenVideo,
        start: VideoStart,
        phone: Option<PhonePlay>,
        private: bool,
        choice: Choice,
    ) {
        let ChosenVideo {
            id,
            version,
            folder,
        } = film;
        // The later choice wins over a film that is still coming back.
        self.returning.take();
        // One chosen in a private session that is over since opens under its policy.
        if !private {
            self.send_due_policy();
        }
        // A new policy drops what was listed before it, and the choice was made from that.
        let mut request = json!({"action":"play","id":id,"lookup":true});
        if let Some(version) = &version {
            request["version"] = Value::String(version.clone());
        // Started over here, a film stays in the edition its place was kept in.
        } else if (phone.is_none() || matches!(start, VideoStart::Resume(_))) && !private {
            if let Some(edition) = self.model.borrow().shelves.edition(&id) {
                request["edition"] = edition.into();
            } // or the core knows it
        } else {
            request["edition"] = "".into();
        }
        if private {
            request["private"] = true.into();
        }
        if !private && folder.len() > 1 {
            request["folder"] = json!(folder);
        }
        let clearings = self.viewing.clearings();
        let hidings = self.hidings.get();
        self.plays_asked.set(self.plays_asked.get() + 1);
        self.send(request, move |me, reply| {
            me.plays_asked.set(me.plays_asked.get().saturating_sub(1));
            if phone.as_ref().is_some_and(|phone| !(phone.wanted)()) {
                me.settled(choice);
                return;
            }
            if !me.is_last(choice) {
                me.settled(choice);
                if let Some(phone) = &phone {
                    phone.fail("Something else was chosen on the player.");
                }
                return;
            }
            // A place that was cleared while the server answered is gone.
            let start = match start {
                VideoStart::Resume(_) if me.viewing.clearings() != clearings => {
                    VideoStart::Beginning
                }
                start => start,
            };
            if me.hidings.get() != hidings {
                // The new policy decides whether it opens, and says so when it does not.
                let film = ChosenVideo {
                    id,
                    version,
                    folder,
                };
                me.open_chosen_video(film, start, phone, private, choice);
                return;
            }
            let failed = |message: &str| {
                me.settled(choice);
                me.set_notice(Some(message));
                me.show_toast(message);
                if let Some(phone) = &phone {
                    phone.fail(message);
                }
            };
            if let Some(error) = reply["error"].as_str() {
                failed(me.policy_error.borrow().as_deref().unwrap_or(error));
                return;
            }
            // Several editions: Direct Play the first one the server lists.
            if version.is_none()
                && let Some(first) = reply["versions"][0]["id"].as_str()
            {
                let film = ChosenVideo {
                    id: id.clone(),
                    version: Some(first.to_owned()),
                    folder,
                };
                me.open_chosen_video(film, start, phone, private, choice);
                return;
            }
            let late = private && !me.state.borrow().private_session;
            let private = private || me.state.borrow().private_session;
            let pos = crate::jellyfin_viewing::start_position(start, &reply, private);
            // A private session keeps no queue of the account.
            let queue = (!private).then_some(&reply).and_then(queue_of_folder);
            let alone = || Some((vec![reply["stream"].as_str()?], 0));
            match queue.clone().or_else(alone) {
                Some((streams, index)) => {
                    let stream = streams[index];
                    if private {
                        // The session can have begun while the server answered.
                        okp_core::jellyfin::chosen_in_private(stream);
                    }
                    let start = || me.start_at(MediaLane::Video, &streams, index, pos);
                    if !crate::playlist_ops::opens_late_after(&me.state, late, start) {
                        failed("OK Player could not start this Jellyfin stream.");
                        return;
                    }
                    me.settled(choice);
                    if queue.is_some() {
                        let batch = &reply["playlistBatch"];
                        me.send(
                            json!({"action":"activateplaylist","batch":batch}),
                            |_, _| {},
                        );
                    }
                    okp_core::jellyfin::film_begins(stream);
                    if private {
                        // Now, and not once it plays: the session may end while it loads.
                        okp_core::jellyfin::film_in_private(stream, pos, true);
                    }
                    if late {
                        crate::playlist_ops::chosen_in_private(&mut me.state.borrow_mut());
                    }
                    me.viewing
                        .watch(me.client(), stream, private, me.viewing_writable.get());
                    me.note_playing(stream, &id, version.clone(), private);
                    if let Some(phone) = &phone {
                        phone.settled.set(true);
                    }
                }
                None => failed("Could not open the original file from Jellyfin."),
            }
        });
    }

    /// A song parked the film that `stream` opened. That address opened once: ask for another
    /// one of the same edition, and go on where the film stopped once it is there. The song
    /// plays until then, and the film stays parked when its server does not give it.
    pub(crate) fn return_film(&self, stream: &str) {
        if self.still_returns(stream) {
            return; // on its way, and nothing was chosen since
        }
        let film = self
            .playing
            .borrow()
            .as_ref()
            .filter(|film| film.stream == stream)
            .cloned();
        let Some(film) = film else {
            self.tell("Open this video again from the Jellyfin library.");
            return;
        };
        if self.model.borrow().user.is_none() {
            self.tell("Sign in to Jellyfin to go back to this video.");
            return;
        }
        *self.returning.borrow_mut() = Some(Returning {
            stream: film.stream.clone(),
            choice: crate::playlist_ops::choose(&self.state),
        });
        self.show_toast("Opening…");
        // Not when it would end the song that plays over a film of the private session. The place in
        // any other film is kept only when it opens under the public policy.
        if okp_core::jellyfin::keeps_place(&film.stream) || self.takes_a_policy() {
            self.send_due_policy();
        }
        // The client plays only what it has listed since the sign-in. A film it no longer
        // lists is in the history, where its place was kept when the song parked it.
        self.send(json!({"action":"row","id":film.id}), move |me, reply| {
            if !me.still_returns(&film.stream) {
                return;
            }
            if reply["error"].is_null() || !me.viewing_writable.get() {
                me.reopen_film(film);
                return;
            }
            let turn = me.shelf_turn.get();
            me.send(ShelfReply::History.request(), move |me, reply| {
                if reply["error"].is_null() {
                    me.take_shelf(turn, &reply);
                }
                if me.still_returns(&film.stream) {
                    me.reopen_film(film);
                }
            });
        });
    }

    fn reopen_film(&self, film: PlayingVideo) {
        let mut request =
            json!({"action":"play","id":film.id,"lookup":true,"private":film.private});
        if let Some(version) = &film.version {
            request["version"] = Value::String(version.clone());
        }
        self.plays_asked.set(self.plays_asked.get() + 1);
        self.send(request, move |me, reply| {
            me.plays_asked.set(me.plays_asked.get().saturating_sub(1));
            if !me.still_returns(&film.stream) {
                return;
            }
            if film.version.is_none()
                && let Some(first) = reply["versions"][0]["id"].as_str()
            {
                let version = Some(first.to_owned());
                me.reopen_film(PlayingVideo { version, ..film });
                return;
            }
            me.returning.take();
            let Some(fresh) = reply["stream"].as_str() else {
                me.tell(
                    me.policy_error
                        .borrow()
                        .as_deref()
                        .or_else(|| reply["error"].as_str())
                        .unwrap_or("Could not open the original file from Jellyfin."),
                );
                return;
            };
            let spent = film.stream.clone();
            *me.playing.borrow_mut() = Some(PlayingVideo {
                stream: fresh.to_owned(),
                ..film
            });
            me.state.borrow_mut().queue_resume.opened_film(fresh);
            let returns = || crate::music_lane::return_parked_film(&me.state, &spent, fresh);
            if !crate::playlist_ops::opens_late(&me.state, returns) {
                me.tell("OK Player could not start this Jellyfin stream.");
                return;
            }
            let private = me.state.borrow().private_session;
            if okp_core::jellyfin::keeps_place(fresh) {
                me.viewing
                    .watch(me.client(), fresh, private, me.viewing_writable.get());
            }
            me.set_notice(None);
            let handler = me.on_played.borrow().clone();
            if let Some(handler) = handler {
                handler(MediaLane::Video);
            }
        });
    }

    /// Whether the viewer still waits for the parked film. Whatever they chose since then wins.
    fn still_returns(&self, stream: &str) -> bool {
        let waits =
            {
                let state = self.state.borrow();
                self.returning.borrow().as_ref().is_some_and(|film| {
                    film.stream == stream && state.last_choice.is_last(film.choice)
                }) && crate::music_lane::parked_library_film(&state).as_deref() == Some(stream)
            };
        if !waits {
            // Only this film's own wait: another one may have begun.
            let mut returning = self.returning.borrow_mut();
            if returning.as_ref().is_some_and(|film| film.stream == stream) {
                *returning = None;
            }
        }
        waits
    }

    fn tell(&self, message: &str) {
        self.set_notice(Some(message));
        self.show_toast(message);
    }

    /// The core accepted `account`. A film parked under an expired sign-in belongs to its own
    /// account only.
    fn accept_account(&self, account: Option<&str>) {
        *self.account.borrow_mut() = account.map(str::to_owned);
        let parked = self.parked_account.take();
        if parked.is_some() && parked.as_deref() != account {
            crate::music_lane::retire_jellyfin(&self.state);
        }
    }

    /// As before the sign-in has come back: nobody knows the account.
    #[cfg(test)]
    pub(crate) fn hide_account(&self) -> (Option<String>, Option<String>) {
        (self.account.take(), self.model.borrow_mut().user.take())
    }

    #[cfg(test)]
    pub(crate) fn show_account(&self, (account, user): (Option<String>, Option<String>)) {
        self.model.borrow_mut().user = user;
        *self.account.borrow_mut() = account;
    }

    /// Whose subtitle choices those for the open film are.
    pub(crate) fn subtitle_film(&self, open: &SubtitleListing) -> SubtitleFilm {
        let (Some(item), Some(edition)) = (&open.item, &open.edition) else {
            return SubtitleFilm::Nobody;
        };
        match self.account.borrow().as_deref() {
            Some(account) => SubtitleFilm::of(account, item, edition),
            // Its server does not name accounts.
            None if self.is_signed_in() => SubtitleFilm::Nobody,
            None => SubtitleFilm::Unknown,
        }
    }

    pub(crate) fn subtitle_edition(
        &self,
        listing: &SubtitleListing,
    ) -> Option<okp_core::jellyfin::SubtitleEdition> {
        Some(okp_core::jellyfin::SubtitleEdition {
            account: self.account.borrow().clone()?,
            item: listing.item.clone()?,
            edition: listing.edition.clone()?,
        })
    }

    fn note_playing(&self, stream: &str, id: &str, version: Option<String>, private: bool) {
        let (credit, artwork) = {
            let model = self.model.borrow();
            let listed = model
                .path
                .iter()
                .rev()
                .flat_map(|folder| &folder.entries)
                .chain(&model.overview)
                .chain(model.found.iter().flat_map(|found| &found.rows))
                .find(|entry| entry["video"]["id"] == id || entry["id"] == id);
            match listed {
                Some(entry) => {
                    let video = Some(&entry["video"])
                        .filter(|video| video.is_object())
                        .unwrap_or(entry);
                    (
                        video_credit(video),
                        entry["artwork"] == true || video["artwork"] == true,
                    )
                }
                None => (
                    model
                        .home_movies
                        .iter()
                        .find(|movie| movie.id == id)
                        .and_then(|movie| movie.year)
                        .map(|year| year.to_string()),
                    false,
                ),
            }
        };
        if artwork {
            self.fetch_artwork(vec![id.to_owned()]);
        }
        self.state.borrow_mut().queue_resume.opened_film(stream);
        *self.playing.borrow_mut() = Some(PlayingVideo {
            stream: stream.to_owned(),
            id: id.to_owned(),
            version: version
                .or_else(|| okp_core::jellyfin::resume_pin(stream).map(|(_, _, edition)| edition)),
            credit,
            private,
        });
    }

    /// The item behind `stream`, when this library opened it.
    pub(crate) fn playing_item(&self, stream: &str) -> Option<String> {
        let playing = self.playing.borrow();
        let playing = playing.as_ref().filter(|video| video.stream == stream)?;
        Some(playing.id.clone())
    }

    /// The credit line and poster of `stream`, when this library opened it.
    pub(crate) fn now_playing(
        &self,
        stream: &str,
    ) -> Option<(Option<String>, Option<gdk::Texture>)> {
        let playing = self.playing.borrow();
        let playing = playing.as_ref().filter(|video| video.stream == stream)?;
        let poster = self.model.borrow().textures.get(&playing.id).cloned();
        Some((playing.credit.clone(), poster))
    }

    fn play_song(&self, entry: &Value) {
        let (Some(id), Some(album)) = (
            entry["id"].as_str().map(str::to_owned),
            self.model.borrow().path.last().cloned(),
        ) else {
            return;
        };
        if album.next.is_some() {
            self.set_notice(Some("The album is still loading. Try again in a moment."));
            return;
        }
        let song_ids: Vec<String> = album
            .entries
            .iter()
            .filter(|row| row["folder"] != true)
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        if let Some(index) = song_ids.iter().position(|s| s == &id) {
            self.queue_songs(album.root, album.id, song_ids, index, false);
        }
    }

    fn queue_songs(
        &self,
        root: String,
        parent: String,
        ids: Vec<String>,
        index: usize,
        append: bool,
    ) {
        let private = self.state.borrow().private_session;
        let choice = if append {
            self.click_on_up_next()
        } else {
            self.choose_album()
        };
        self.queue_chosen_songs(root, parent, ids, index, append, private, choice);
    }

    /// `private`: they were chosen in a private session, which may be over by now.
    /// `choice`: its number, or that of the click on Up Next.
    #[expect(clippy::too_many_arguments)]
    fn queue_chosen_songs(
        &self,
        root: String,
        parent: String,
        ids: Vec<String>,
        index: usize,
        append: bool,
        private: bool,
        choice: Choice,
    ) {
        let hidings = self.hidings.get();
        self.plays_asked.set(self.plays_asked.get() + 1);
        self.send(
            json!({"action":"queuemusic","root":root,"parent":parent,"ids":ids}),
            move |me, reply| {
                me.plays_asked.set(me.plays_asked.get().saturating_sub(1));
                // Whatever was chosen since is the later choice.
                if !append && !me.is_last(choice) {
                    me.settled(choice);
                    return;
                }
                if me.hidings.get() != hidings {
                    me.album_failed(choice, CHOOSE_ALBUM_AGAIN);
                    return;
                }
                let urls: Vec<_> = reply["streams"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if urls.is_empty() {
                    me.album_failed(
                        choice,
                        reply["error"]
                            .as_str()
                            .unwrap_or("This album is unavailable."),
                    );
                    return;
                }
                let items = urls
                    .iter()
                    .map(|url| PlaylistItem::Url((*url).to_owned()))
                    .collect();
                let late = private && !me.state.borrow().private_session;
                if append && late && crate::music_lane::appends_in_public(&me.state.borrow()) {
                    // Up Next may be another one by now, and a public one would name them.
                    me.show_toast("The private session is over. Add the album again.");
                    return;
                }
                if append {
                    let title = me
                        .model
                        .borrow()
                        .music_albums
                        .iter()
                        .find(|album| album.id == parent)
                        .map(|album| album.title.clone());
                    me.add_album(
                        items,
                        private,
                        choice,
                        title.as_deref().unwrap_or("the album"),
                    );
                    return;
                }
                let starts = crate::playlist_ops::opens_late_after(&me.state, late, || {
                    crate::music_lane::start_lane(&me.state, MediaLane::Music, items, index, 0.0)
                });
                if starts {
                    me.settled(choice);
                    if let Some(handler) = me.on_played.borrow().clone() {
                        handler(MediaLane::Music);
                    }
                } else {
                    me.album_failed(choice, "Could not start this album.");
                    return;
                }
                let mut state = me.state.borrow_mut();
                if private {
                    crate::playlist_ops::chosen_in_private(&mut state);
                }
                for url in urls {
                    if let Some(title) = okp_core::jellyfin::direct_play_title(url) {
                        state.playlist.set_url_title(url.to_owned(), title);
                    }
                }
            },
        );
    }

    fn start_at(&self, lane: MediaLane, streams: &[&str], index: usize, position: f64) -> bool {
        self.set_notice(None);
        let titles: Vec<_> = streams
            .iter()
            .filter_map(|stream| {
                let title = okp_core::jellyfin::direct_play_title(stream)?;
                Some(((*stream).to_owned(), title))
            })
            .collect();
        let items = streams
            .iter()
            .map(|stream| PlaylistItem::Url((*stream).to_owned()))
            .collect();
        if crate::music_lane::start_lane(&self.state, lane, items, index, position) {
            for (stream, title) in titles {
                self.state
                    .borrow_mut()
                    .playlist
                    .set_url_title(stream, title);
            }
            let handler = self.on_played.borrow().clone();
            if let Some(handler) = handler {
                handler(lane);
            }
            true
        } else {
            let message = "OK Player could not start this Jellyfin stream.";
            self.set_notice(Some(message));
            self.show_toast(message);
            false
        }
    }

    /// Fetch a film's backdrop once; the Home handler hears of it with the other textures.
    pub(crate) fn request_backdrop(&self, id: &str) {
        let key = backdrop_key(id);
        {
            let mut model = self.model.borrow_mut();
            if model.textures.contains_key(&key) || !model.requested_art.insert(key.clone()) {
                return;
            }
        }
        self.send(json!({"action":"backdrop","id":id}), move |me, reply| {
            let Some(texture) = reply["images"]
                .as_object()
                .and_then(|images| images.values().next())
                .and_then(Value::as_str)
                .map(glib::base64_decode)
                .and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok())
            else {
                return;
            };
            me.model.borrow_mut().textures.insert(key, texture);
            me.notify_home_movies();
        });
    }

    fn fetch_artwork(&self, ids: Vec<String>) {
        let wanted: Vec<String> = {
            let mut model = self.model.borrow_mut();
            let fresh: Vec<String> = ids
                .into_iter()
                .filter(|id| !model.textures.contains_key(id) && !model.requested_art.contains(id))
                .collect();
            model.requested_art.extend(fresh.iter().cloned());
            fresh
        };
        self.model.borrow_mut().artwork_queue.extend(wanted);
        self.fetch_next_artwork();
    }

    fn fetch_next_artwork(&self) {
        let batch = {
            let mut model = self.model.borrow_mut();
            if model.fetching_art || model.artwork_queue.is_empty() {
                return;
            }
            model.fetching_art = true;
            let count = ARTWORK_BATCH.min(model.artwork_queue.len());
            model.artwork_queue.drain(..count).collect::<Vec<_>>()
        };
        {
            self.send(
                json!({"action":"artworks","ids":batch}),
                move |me, reply| {
                    me.model.borrow_mut().fetching_art = false;
                    me.fetch_next_artwork();
                    me.show_images(&reply);
                },
            );
        }
    }

    /// Put the pictures of a reply wherever their items are shown.
    fn show_images(&self, reply: &Value) {
        let Some(images) = reply["images"].as_object() else {
            return;
        };
        let mut movie_hit = false;
        let mut music_hit = false;
        for (id, image) in images {
            let Some(encoded) = image.as_str() else {
                continue;
            };
            let bytes = glib::base64_decode(encoded);
            let Ok(texture) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) else {
                continue;
            };
            {
                let mut model = self.model.borrow_mut();
                model.textures.insert(id.clone(), texture.clone());
                if model
                    .home_movies
                    .iter()
                    .any(|m| m.cover.as_ref().unwrap_or(&m.id) == id)
                {
                    movie_hit = true;
                }
                if model.music_albums.iter().any(|a| &a.id == id) {
                    music_hit = true;
                }
            }
            self.apply_texture(id, &texture);
        }
        if movie_hit {
            self.notify_home_movies();
        }
        if music_hit {
            self.notify_music_albums();
        }
    }

    /// The server has no picture for these videos: make one from a frame, one after another.
    fn make_stills(&self, ids: Vec<String>) {
        {
            let mut model = self.model.borrow_mut();
            for id in ids {
                if !model.textures.contains_key(&id) && model.requested_art.insert(id.clone()) {
                    model.still_queue.push_back(id);
                }
            }
        }
        self.make_next_still();
    }

    /// The page of this video is open: it does not wait for the others.
    fn make_still_first(&self, id: &str) {
        {
            let mut model = self.model.borrow_mut();
            if let Some(at) = model.still_queue.iter().position(|waits| waits == id) {
                model.still_queue.remove(at);
            } else if !model.requested_art.insert(id.to_owned()) {
                return; // under way, or it came to nothing
            }
            model.still_queue.push_front(id.to_owned());
        }
        self.make_next_still();
    }

    /// Another page is shown: only Home still waits for its own.
    fn forget_waiting_stills(&self) {
        let mut guard = self.model.borrow_mut();
        let model = &mut *guard;
        let home: HashSet<_> = model.home_movies.iter().map(|movie| &movie.id).collect();
        let requested = &mut model.requested_art;
        model.still_queue.retain(|id| {
            let stays = home.contains(id);
            if !stays {
                requested.remove(id);
            }
            stays
        });
    }

    fn make_next_still(&self) {
        if self.stills_wait.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let id = {
            let mut model = self.model.borrow_mut();
            if model.making_still {
                return;
            }
            let Some(id) = model.still_queue.pop_front() else {
                return;
            };
            model.making_still = true;
            model.still_of = (id.clone(), false);
            id
        };
        self.send(json!({"action":"still","id":id}), move |me, reply| {
            let Some(stream) = reply["stream"].as_str().map(str::to_owned) else {
                me.still_done(&reply);
                return;
            };
            let session = me.client.borrow().clone();
            let weak = Rc::downgrade(me);
            let stop = Arc::clone(&me.stills_wait);
            glib::spawn_future_local(async move {
                let made =
                    gtk::gio::spawn_blocking(move || crate::video_still::take(&stream, &stop));
                let jpeg = made.await.ok().flatten();
                let Some(me) = weak.upgrade() else { return };
                if !Arc::ptr_eq(&session, &me.client.borrow()) {
                    return; // another account has a queue of its own
                }
                let Some(jpeg) = jpeg else {
                    if me.stills_wait.load(std::sync::atomic::Ordering::Acquire) {
                        me.model.borrow_mut().still_queue.push_front(id); // a film has started
                    }
                    me.still_done(&Value::Null);
                    return;
                };
                let image = glib::base64_encode(&jpeg);
                me.send(
                    json!({"action":"keepstill","id":id,"image":image.as_str()}),
                    |me, reply| me.still_done(&reply),
                );
            });
        });
    }

    fn still_done(&self, reply: &Value) {
        let outdated = {
            let mut model = self.model.borrow_mut();
            model.making_still = false;
            std::mem::take(&mut model.still_of).1
        };
        if !outdated {
            self.show_images(reply);
        }
        self.make_next_still();
    }

    fn apply_texture(&self, id: &str, texture: &gdk::Texture) {
        self.apply_texture_in(self.grid.first_child(), id, texture);
        self.apply_texture_in(self.shelves_box.first_child(), id, texture);
        self.apply_texture_in(self.details_box.first_child(), id, texture);
    }

    fn apply_texture_in(&self, first: Option<gtk::Widget>, id: &str, texture: &gdk::Texture) {
        let mut child = first;
        while let Some(widget) = child {
            if let Some(picture) = find_picture(&widget, id) {
                picture.set_paintable(Some(texture));
                if let Some(overlay) = picture
                    .parent()
                    .and_then(|p| p.downcast::<gtk::Overlay>().ok())
                    && let Some(base) = overlay.child()
                {
                    if let Some(inner) = base.first_child() {
                        inner.set_visible(false);
                    } else {
                        base.set_visible(false);
                    }
                }
            }
            child = widget.next_sibling();
        }
    }
}

/// What a chapter is called and where it starts.
fn chapter_label(chapter: &Value) -> (&str, f64) {
    (
        chapter["name"].as_str().unwrap_or("Chapter"),
        chapter["startSeconds"].as_f64().unwrap_or(0.0),
    )
}

/// The chapters of a film the server has no pictures of.
fn chapter_buttons(chapters: &[Value], play: &Rc<dyn Fn(f64)>) -> gtk::Widget {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
    for chapter in chapters {
        let (name, start) = chapter_label(chapter);
        let button = gtk::Button::with_label(&format!(
            "{}   {name}",
            okp_core::music_library::format_clock(start)
        ));
        button.add_css_class("okp-library-secondary-btn");
        button.set_has_frame(false);
        button.set_halign(gtk::Align::Start);
        let play = Rc::clone(play);
        button.connect_clicked(move |_| play(start));
        list.append(&button);
    }
    list.upcast()
}

const CHAPTER_CARD_WIDTH: i32 = 208;
const CHAPTER_CARD_HEIGHT: i32 = 117;

/// The chapters as pictures with the time on them and the name below. The pictures arrive one
/// after another; a chapter without one keeps its place empty.
fn chapter_cards(chapters: &[Value], key: String, play: &Rc<dyn Fn(f64)>) -> gtk::Widget {
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_halign(gtk::Align::Start);
    flow.set_column_spacing(8);
    flow.set_row_spacing(8);
    flow.set_min_children_per_line(1);
    flow.set_max_children_per_line(6);
    let mut pictures = Vec::new();
    for chapter in chapters {
        let (name, start) = chapter_label(chapter);
        // The picture lies over an empty base, so its own size never changes the card.
        let frame = gtk::Overlay::new();
        frame.add_css_class("okp-chapter-thumb");
        frame.set_overflow(gtk::Overflow::Hidden);
        let base = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        base.set_size_request(CHAPTER_CARD_WIDTH, CHAPTER_CARD_HEIGHT);
        frame.set_child(Some(&base));
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        frame.add_overlay(&picture);
        pictures.push(picture.downgrade());
        let time = gtk::Label::new(Some(&okp_core::music_library::format_clock(start)));
        time.add_css_class("okp-chapter-time-badge");
        time.set_halign(gtk::Align::End);
        time.set_valign(gtk::Align::End);
        time.set_margin_end(6);
        time.set_margin_bottom(6);
        frame.add_overlay(&time);

        let title = gtk::Label::new(Some(name));
        title.add_css_class("okp-library-row-title");
        title.set_xalign(0.0);
        title.set_ellipsize(pango::EllipsizeMode::End);
        title.set_max_width_chars(1);
        title.set_hexpand(true);

        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.append(&frame);
        card.append(&title);
        let button = gtk::Button::new();
        button.add_css_class("okp-library-chapter-card");
        button.set_has_frame(false);
        button.set_tooltip_text(Some(name));
        button.set_child(Some(&card));
        let play = Rc::clone(play);
        button.connect_clicked(move |_| play(start));
        flow.insert(&button, -1);
        if let Some(cell) = button.parent() {
            cell.set_focusable(false); // the button inside takes the keyboard
        }
    }

    let (sender, arrived) = std::sync::mpsc::channel();
    let count = pictures.len();
    std::thread::spawn(move || {
        for index in 0..count {
            let picture = okp_core::jellyfin::chapter_picture(&key, index);
            // Nobody looks at the page any more.
            if sender.send((index, picture)).is_err() {
                return;
            }
        }
    });
    let page = flow.downgrade();
    glib::timeout_add_local(Duration::from_millis(40), move || {
        if page.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        loop {
            match arrived.try_recv() {
                Ok((index, Some(jpeg))) => {
                    if let Some(picture) = pictures[index].upgrade()
                        && let Ok(texture) =
                            gdk::Texture::from_bytes(&glib::Bytes::from_owned(jpeg))
                    {
                        picture.set_paintable(Some(&texture));
                    }
                }
                Ok((_, None)) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return glib::ControlFlow::Break;
                }
            }
        }
    });
    flow.upcast()
}

fn find_picture(widget: &gtk::Widget, id: &str) -> Option<gtk::Picture> {
    if let Some(picture) = widget.downcast_ref::<gtk::Picture>()
        && picture.widget_name() == id
    {
        return Some(picture.clone());
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        if let Some(found) = find_picture(&next, id) {
            return Some(found);
        }
        child = next.next_sibling();
    }
    None
}

/// The id "This computer" goes by among the collections of the toolbar.
const COMPUTER_ID: &str = "okp:this-computer";
/// Width of the list of libraries.
const SIDE_WIDTH: i32 = 190;
/// The same in a narrow window, without icons.
const SIDE_WIDTH_NARROW: i32 = 104;
/// Space between two cards of the Library grid.
const GRID_COLUMN_SPACING: u32 = 14;
/// Width of the filter field in a wide toolbar.
const LIBRARY_FILTER_WIDTH: i32 = 180;

fn collection_icon(collection: &str) -> &'static str {
    match collection {
        "movies" | "tvshows" | "homevideos" | "musicvideos" => "okp-video-x-generic-symbolic",
        "music" => "okp-audio-x-generic-symbolic",
        "playlists" => "okp-view-list-symbolic",
        "photos" => "okp-image-x-generic-symbolic",
        _ => "okp-document-open-symbolic",
    }
}

/// What the toolbar lists, in order: the overview, the server's collections, then this
/// computer. Pure, so the order and the names are testable without a display.
pub(crate) fn toolbar_collections(roots: &[Value]) -> Vec<(String, String, &'static str)> {
    let mut entries = vec![(
        String::new(),
        "Overview".to_owned(),
        "okp-view-list-symbolic",
    )];
    entries.extend(roots.iter().filter_map(|root| {
        let id = root["id"].as_str()?;
        Some((
            id.to_owned(),
            root["title"].as_str().unwrap_or("Library").to_owned(),
            collection_icon(root["collection"].as_str().unwrap_or("")),
        ))
    }));
    entries.push((
        COMPUTER_ID.to_owned(),
        "This computer".to_owned(),
        "okp-network-server-symbolic",
    ));
    entries
}

/// The list of libraries beside the connected page, and the row above the page: its name, then
/// Filter and Sort. In a narrow window Sort keeps its icon and the filter becomes a field on
/// request; the libraries stay where they are.
pub(crate) struct LibraryToolbar {
    pub(crate) row: gtk::Box,
    /// The libraries on the left of every page.
    pub(crate) side: gtk::ScrolledWindow,
    libraries: gtk::Box,
    /// What the list was built from: the id and name of each library and its adult mark.
    listed: RefCell<Vec<(String, String, bool)>>,
    crumb: gtk::Box,
    pub(crate) back: gtk::Button,
    pub(crate) crumb_title: gtk::Label,
    spacer: gtk::Box,
    pub(crate) filter: gtk::SearchEntry,
    pub(crate) filter_toggle: gtk::ToggleButton,
    pub(crate) sort_button: gtk::MenuButton,
    sort_face: gtk::Box,
    sort_label: gtk::Label,
    /// Grid / List: two underlined tabs wide, one icon button narrow.
    view_tabs: gtk::Box,
    pub(crate) grid_tab: gtk::Button,
    pub(crate) list_tab: gtk::Button,
    pub(crate) view_toggle: gtk::Button,
    /// The view on screen; `None` where there is no choice (an album's songs).
    view: Cell<Option<LibraryView>>,
    narrow: Cell<bool>,
    pub(crate) sort_rows: Vec<(LibrarySort, gtk::Button)>,
    sort_checks: Vec<(LibrarySort, gtk::Image)>,
    account_button: gtk::MenuButton,
    account_label: gtk::Label,
    pub(crate) account_show_adult: gtk::Button,
    account_show_adult_check: gtk::Image,
    pub(crate) account_sign_out: gtk::Button,
    buttons: RefCell<Vec<(String, gtk::Button)>>,
}

impl LibraryToolbar {
    fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("okp-library-toolbar");

        let libraries = gtk::Box::new(gtk::Orientation::Vertical, 2);
        libraries.add_css_class("okp-library-side-list");
        let side = gtk::ScrolledWindow::new();
        side.add_css_class("okp-library-side");
        side.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        side.set_vexpand(true);
        side.set_child(Some(&libraries));
        side.set_size_request(SIDE_WIDTH, -1);

        let crumb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        crumb.add_css_class("okp-library-crumb");
        crumb.set_valign(gtk::Align::Center);
        let back = gtk::Button::from_icon_name("okp-go-previous-symbolic");
        back.add_css_class("okp-library-icon-btn");
        back.set_has_frame(false);
        back.set_valign(gtk::Align::Center);
        back.set_tooltip_text(Some("Back"));
        crumb.append(&back);
        let crumb_title = gtk::Label::new(None);
        crumb_title.add_css_class("okp-library-crumb-title");
        crumb_title.set_xalign(0.0);
        crumb_title.set_ellipsize(pango::EllipsizeMode::End);
        crumb_title.set_width_chars(1);
        crumb_title.set_max_width_chars(40);
        crumb.append(&crumb_title);
        row.append(&crumb);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        row.append(&spacer);

        let filter = chrome_search_entry();
        filter.set_placeholder_text(Some("Filter"));
        filter.add_css_class("okp-library-search");
        filter.set_valign(gtk::Align::Center);
        row.append(&filter);
        let filter_toggle = gtk::ToggleButton::new();
        filter_toggle.add_css_class("okp-library-icon-btn");
        filter_toggle.set_has_frame(false);
        filter_toggle.set_valign(gtk::Align::Center);
        filter_toggle.set_icon_name("okp-system-search-symbolic");
        filter_toggle.set_tooltip_text(Some("Filter"));
        row.append(&filter_toggle);

        let view_tabs = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        view_tabs.add_css_class("okp-library-view-tabs");
        view_tabs.set_valign(gtk::Align::Center);
        let grid_tab = gtk::Button::with_label("Grid");
        let list_tab = gtk::Button::with_label("List");
        for tab in [&grid_tab, &list_tab] {
            tab.add_css_class("okp-view-tab");
            tab.set_has_frame(false);
            view_tabs.append(tab);
        }
        row.append(&view_tabs);
        let view_toggle = gtk::Button::from_icon_name("okp-view-list-symbolic");
        view_toggle.add_css_class("okp-library-icon-btn");
        view_toggle.set_has_frame(false);
        view_toggle.set_valign(gtk::Align::Center);
        view_toggle.set_tooltip_text(Some("Show as list"));
        row.append(&view_toggle);

        // Centred in its button, so the icon alone sits in the middle of a narrow 32 px
        // square once the word is hidden.
        let sort_face = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        sort_face.set_halign(gtk::Align::Center);
        sort_face.set_valign(gtk::Align::Center);
        let sort_icon = gtk::Image::from_icon_name("okp-arrow-down-up-symbolic");
        sort_icon.add_css_class("okp-library-sort-icon");
        sort_icon.set_pixel_size(14);
        sort_face.append(&sort_icon);
        let sort_label = gtk::Label::new(Some("Sort"));
        sort_face.append(&sort_label);
        let sort_button = gtk::MenuButton::new();
        sort_button.add_css_class("okp-library-sort");
        sort_button.set_has_frame(false);
        sort_button.set_valign(gtk::Align::Center);
        sort_button.set_child(Some(&sort_face));
        sort_button.set_tooltip_text(Some("Sort"));
        sort_button.update_property(&[gtk::accessible::Property::Label("Sort")]);
        let sort_popover = gtk::Popover::new();
        sort_popover.add_css_class("okp-browse-popover");
        sort_popover.set_has_arrow(false);
        let sort_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        sort_list.add_css_class("okp-topbar-menu");
        let mut sort_rows = Vec::new();
        let mut sort_checks = Vec::new();
        for sort in LibrarySort::ALL {
            let (row, check) = crate::top_bar::menu_row(sort.label(), "", true);
            sort_list.append(&row);
            sort_rows.push((sort, row));
            sort_checks.push((sort, check));
        }
        sort_popover.set_child(Some(&sort_list));
        sort_button.set_popover(Some(&sort_popover));
        row.append(&sort_button);

        let account_button = gtk::MenuButton::new();
        account_button.add_css_class("okp-library-icon-btn");
        account_button.add_css_class("okp-library-account");
        account_button.set_has_frame(false);
        account_button.set_valign(gtk::Align::Center);
        account_button.set_icon_name("okp-network-server-symbolic");
        account_button.set_tooltip_text(Some("Jellyfin account"));
        let account_popover = gtk::Popover::new();
        account_popover.add_css_class("okp-browse-popover");
        account_popover.set_has_arrow(false);
        let account_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        account_list.add_css_class("okp-topbar-menu");
        let account_label = gtk::Label::new(None);
        account_label.add_css_class("okp-library-account-label");
        account_label.set_xalign(0.0);
        account_label.set_ellipsize(pango::EllipsizeMode::End);
        account_label.set_max_width_chars(30);
        account_list.append(&account_label);
        let (account_show_adult, account_show_adult_check) =
            crate::top_bar::menu_row("Show adult content", "", true);
        account_list.append(&account_show_adult);
        let (account_sign_out, _) = crate::top_bar::menu_row("Sign Out", "", false);
        account_list.append(&account_sign_out);
        account_popover.set_child(Some(&account_list));
        account_button.set_popover(Some(&account_popover));
        row.append(&account_button);

        let toolbar = Self {
            row,
            side,
            libraries,
            listed: RefCell::default(),
            crumb,
            back,
            crumb_title,
            spacer,
            filter,
            filter_toggle,
            sort_button,
            sort_face,
            sort_label,
            view_tabs,
            grid_tab,
            list_tab,
            view_toggle,
            view: Cell::new(None),
            narrow: Cell::new(false),
            sort_rows,
            sort_checks,
            account_button,
            account_label,
            account_show_adult,
            account_show_adult_check,
            account_sign_out,
            buttons: RefCell::new(Vec::new()),
        };
        for row in [&toolbar.account_show_adult, &toolbar.account_sign_out] {
            let account = toolbar.account_button.clone();
            row.connect_clicked(move |_| account.popdown());
        }
        toolbar.show_sort(LibrarySort::Default);
        toolbar.layout(false, false, false);
        toolbar
    }

    /// Who is signed in, for the account menu.
    fn set_account(&self, user: &str) {
        let text = if user.is_empty() {
            String::new()
        } else {
            format!("Jellyfin · {user}")
        };
        self.account_label.set_text(&text);
    }

    fn set_show_adult(&self, enabled: bool) {
        self.account_show_adult_check
            .set_opacity(if enabled { 1.0 } else { 0.0 });
    }

    /// Mark the view on screen; `None` hides the choice.
    fn show_view(&self, view: Option<LibraryView>) {
        self.view.set(view);
        for (tab, this) in [
            (&self.grid_tab, LibraryView::Grid),
            (&self.list_tab, LibraryView::List),
        ] {
            if view == Some(this) {
                tab.add_css_class("is-selected");
            } else {
                tab.remove_css_class("is-selected");
            }
        }
        let (icon, tip) = match view {
            Some(LibraryView::List) => ("okp-view-grid-symbolic", "Show as grid"),
            _ => ("okp-view-list-symbolic", "Show as list"),
        };
        self.view_toggle.set_icon_name(icon);
        self.view_toggle.set_tooltip_text(Some(tip));
        self.view_toggle
            .update_property(&[gtk::accessible::Property::Label(tip)]);
        let narrow = self.narrow.get();
        self.view_tabs.set_visible(view.is_some() && !narrow);
        self.view_toggle.set_visible(view.is_some() && narrow);
    }

    fn show_sort(&self, current: LibrarySort) {
        for (sort, check) in &self.sort_checks {
            check.set_opacity(if *sort == current { 1.0 } else { 0.0 });
        }
    }

    /// Show these libraries, `active` marked. True when the list was built anew: otherwise its
    /// buttons stay, and with them the focus.
    fn set_collections(&self, roots: &[Value], adult: &[String], active: &str) -> bool {
        let entries = if roots.is_empty() {
            Vec::new()
        } else {
            toolbar_collections(roots)
        };
        let listed: Vec<_> = entries
            .iter()
            .map(|(id, title, _)| (id.clone(), title.clone(), adult.contains(id)))
            .collect();
        let anew = *self.listed.borrow() != listed;
        if anew {
            while let Some(child) = self.libraries.first_child() {
                self.libraries.remove(&child);
            }
            let mut buttons = Vec::new();
            for (id, title, icon) in &entries {
                if id == COMPUTER_ID {
                    self.libraries
                        .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                }
                let face = gtk::Box::new(gtk::Orientation::Horizontal, 9);
                let icon = gtk::Image::from_icon_name(icon);
                icon.set_pixel_size(15);
                icon.set_visible(!self.narrow.get());
                face.append(&icon);
                let name = gtk::Label::new(Some(title));
                name.set_xalign(0.0);
                name.set_hexpand(true);
                name.set_width_chars(1);
                name.set_ellipsize(pango::EllipsizeMode::End);
                face.append(&name);
                let button = gtk::Button::new();
                button.add_css_class("okp-library-side-row");
                button.set_has_frame(false);
                button.set_child(Some(&face));
                button.set_tooltip_text(Some(title));
                self.libraries.append(&button);
                buttons.push((id.clone(), button));
            }
            *self.buttons.borrow_mut() = buttons;
            *self.listed.borrow_mut() = listed;
        }
        for (id, button) in self.buttons.borrow().iter() {
            if id == active {
                button.add_css_class("is-selected");
            } else {
                button.remove_css_class("is-selected");
            }
        }
        anew
    }

    fn collection_buttons(&self) -> Vec<(String, gtk::Button)> {
        self.buttons.borrow().clone()
    }

    /// Which parts of the row are shown. Sort is always one of them.
    fn layout(&self, narrow: bool, filter_open: bool, in_folder: bool) {
        let parts = toolbar_parts(narrow, filter_open);
        self.crumb.set_visible(parts.crumb);
        self.back.set_visible(in_folder);
        self.side
            .set_size_request(if narrow { SIDE_WIDTH_NARROW } else { SIDE_WIDTH }, -1);
        for (_, button) in self.buttons.borrow().iter() {
            let icon = button.child().and_then(|face| face.first_child());
            if let Some(icon) = icon {
                icon.set_visible(!narrow);
            }
        }
        self.spacer.set_visible(!parts.filter_wide);
        self.filter.set_visible(parts.filter);
        self.filter.set_hexpand(parts.filter_wide);
        self.filter
            .set_size_request(if narrow { -1 } else { LIBRARY_FILTER_WIDTH }, -1);
        self.filter_toggle.set_visible(parts.filter_toggle);
        self.sort_button.set_visible(parts.sort);
        self.sort_label.set_visible(parts.sort_label);
        self.sort_face
            .set_spacing(if parts.sort_label { 6 } else { 0 });
        self.narrow.set(narrow);
        let view = self.view.get();
        self.view_tabs.set_visible(view.is_some() && !narrow);
        self.view_toggle
            .set_visible(view.is_some() && narrow && !parts.filter_wide);
    }
}

/// What the Library toolbar shows for a window width and an open narrow filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolbarParts {
    /// The name of the page.
    pub(crate) crumb: bool,
    pub(crate) filter: bool,
    /// The filter field takes the row (a narrow window, opened on request).
    pub(crate) filter_wide: bool,
    pub(crate) filter_toggle: bool,
    pub(crate) sort: bool,
    pub(crate) sort_label: bool,
}

pub(crate) fn toolbar_parts(narrow: bool, filter_open: bool) -> ToolbarParts {
    let filter_wide = narrow && filter_open;
    ToolbarParts {
        crumb: !filter_wide,
        filter: !narrow || filter_open,
        filter_wide,
        filter_toggle: narrow,
        // Sort is never what a narrow window gives up: it keeps its icon.
        sort: true,
        sort_label: !narrow,
    }
}

/// "This computer": what the Music folder holds and the two ways to play from it.
fn local_source_card() -> (gtk::Box, gtk::Label, gtk::Button, gtk::Button) {
    let local = gtk::Box::new(gtk::Orientation::Vertical, 6);
    local.add_css_class("okp-library-source");
    local.set_valign(gtk::Align::Start);
    let local_eyebrow = gtk::Label::new(Some("This computer"));
    local_eyebrow.add_css_class("okp-library-source-eyebrow");
    local_eyebrow.set_xalign(0.0);
    local.append(&local_eyebrow);
    let local_title = gtk::Label::new(Some(&local_albums_title(0)));
    local_title.add_css_class("okp-library-source-title");
    local_title.set_xalign(0.0);
    local_title.set_wrap(true);
    local.append(&local_title);
    let local_detail = gtk::Label::new(Some(&format!(
        "{}  ·  films and other files open from anywhere",
        local_music_folder_label()
    )));
    local_detail.add_css_class("okp-library-source-detail");
    local_detail.set_xalign(0.0);
    local_detail.set_wrap(true);
    local_detail.set_wrap_mode(pango::WrapMode::WordChar);
    local_detail.set_max_width_chars(36);
    local.append(&local_detail);
    let local_actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    local_actions.add_css_class("okp-library-source-actions");
    let open_music = gtk::Button::with_label("Open Music");
    open_music.add_css_class("okp-library-secondary-btn");
    open_music.set_has_frame(false);
    local_actions.append(&open_music);
    let open_file = gtk::Button::with_label("Open file or folder…");
    open_file.add_css_class("okp-library-secondary-btn");
    open_file.set_has_frame(false);
    local_actions.append(&open_file);
    local.append(&local_actions);
    (local, local_title, open_music, open_file)
}

/// Width of one source card on the not-connected page: two fit side by side from 800 up.
const SOURCE_CARD_WIDTH: i32 = 360;

/// What this computer holds, in the words of the not-connected page.
pub(crate) fn local_albums_title(albums: usize) -> String {
    match albums {
        0 => "No albums in Music yet".to_owned(),
        1 => "1 album in Music".to_owned(),
        albums => format!("{albums} albums in Music"),
    }
}

/// The Music folder as the page names it: under the home folder it starts with `~`.
pub(crate) fn local_music_folder_label() -> String {
    let Some(root) = crate::music_view::music_library_root() else {
        return "Music folder".to_owned();
    };
    let home = env::var_os("HOME").map(PathBuf::from);
    match home
        .as_deref()
        .and_then(|home| root.strip_prefix(home).ok())
    {
        Some(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => root.display().to_string(),
    }
}

pub(crate) const LIBRARY_CSS: &str = "
        /* OK Player III Library and Jellyfin (jellyfin_view.rs). */
        .okp-library-page { padding: 0; }
        /* Not connected: the two sources as two quiet cards under the bar. */
        .okp-library-sources { padding: 72px 20px 32px 20px; background: transparent; }
        .okp-library-source { padding: 24px 24px 22px 24px; border-radius: 16px; }
        .okp-idle-canvas.is-light .okp-library-source { background: @okp_light_surface_raised; border: 1px solid @okp_light_border_subtle; }
        .okp-idle-canvas.is-dark .okp-library-source { background: alpha(@okp_dark_text, 0.045); border: 1px solid alpha(@okp_dark_text, 0.09); }
        .okp-library-source entry { min-height: 34px; }
        .okp-library-source-eyebrow { font-size: 12px; font-weight: 650; }
        .okp-library-source-title { font-size: 20px; font-weight: 700; letter-spacing: -0.01em; }
        .okp-library-source-detail { font-size: 13px; margin-bottom: 6px; }
        .okp-library-source-actions { margin-top: 8px; }
        .okp-idle-canvas.is-light .okp-library-source-title { color: @okp_light_text; }
        .okp-idle-canvas.is-dark .okp-library-source-title { color: @okp_dark_text; }
        .okp-idle-canvas.is-light .okp-library-source-eyebrow, .okp-idle-canvas.is-light .okp-library-source-detail { color: @okp_light_text_muted; }
        .okp-idle-canvas.is-dark .okp-library-source-eyebrow, .okp-idle-canvas.is-dark .okp-library-source-detail { color: @okp_dark_text_muted; }
        /* The bar of the window lies over the top of every page (#1813). */
        .okp-library-notice { margin: 60px 24px 0 24px; padding: 10px 14px; border-radius: 10px; font-size: 13px; }
        .okp-idle-canvas.is-light .okp-library-notice { background: alpha(@okp_light_accent, 0.12); color: @okp_light_text; }
        .okp-idle-canvas.is-dark .okp-library-notice { background: alpha(@okp_dark_accent, 0.18); color: @okp_dark_text; }
        .okp-library-quick-code { font-size: 15px; font-weight: 700; margin-top: 8px; }
        /* Connected: one 44 px toolbar on the page gutter (24 px, 16 px narrow), the grid
           under it. Tabs reuse the History view tabs (button.okp-view-tab). */
        .okp-library-toolbar { min-height: 44px; margin: 52px 24px 0 24px; padding: 0; }
        .okp-library-page.is-narrow .okp-library-toolbar { margin: 52px 16px 0 16px; }
        .okp-library-page.is-narrow .okp-library-notice { margin: 60px 16px 0 16px; }
        .okp-library-page.has-notice .okp-library-toolbar { margin-top: 4px; }
        .okp-library-page.has-notice .okp-library-sources { padding-top: 16px; }
        .is-light .okp-library-toolbar { border-bottom: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-library-toolbar { border-bottom: 1px solid @okp_dark_border_subtle; }
        .okp-library-side { padding: 52px 0 0 0; }
        .is-light .okp-library-side { border-right: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-library-side { border-right: 1px solid @okp_dark_border_subtle; }
        .okp-library-page.has-notice .okp-library-side { padding-top: 4px; }
        .okp-library-side-list { padding: 8px 10px 16px 14px; }
        .okp-library-page.is-narrow .okp-library-side-list { padding: 8px 4px 16px 8px; }
        button.okp-library-side-row { min-height: 34px; padding: 0 10px; border: none; border-radius: 8px; background: transparent; box-shadow: none; font-size: 13.5px; font-weight: 500; }
        .okp-library-page.is-narrow button.okp-library-side-row { padding: 0 6px; font-size: 12.5px; }
        .is-light button.okp-library-side-row { color: @okp_light_text; }
        .is-dark button.okp-library-side-row { color: @okp_dark_text; }
        .is-light button.okp-library-side-row:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-library-side-row:hover { background: alpha(@okp_dark_text, 0.08); }
        .is-light button.okp-library-side-row.is-selected { background: @okp_light_selected; font-weight: 650; }
        .is-dark button.okp-library-side-row.is-selected { background: @okp_dark_selected; font-weight: 650; }
        .okp-library-side-list separator { margin: 8px 4px; }
        .okp-library-shelves { padding: 6px 0 24px 0; }
        .okp-library-shelf-title { font-size: 16px; font-weight: 700; }
        .okp-library-shelf > .okp-library-shelf-title { margin: 18px 24px 0 24px; }
        button.okp-library-shelf-link { margin: 12px 16px -6px 16px; padding: 4px 8px; min-height: 26px; border: none; border-radius: 8px; background: transparent; box-shadow: none; }
        .is-light .okp-library-shelf-title, .is-light button.okp-library-shelf-link { color: @okp_light_text; }
        .is-dark .okp-library-shelf-title, .is-dark button.okp-library-shelf-link { color: @okp_dark_text; }
        .is-light button.okp-library-shelf-link:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-library-shelf-link:hover { background: alpha(@okp_dark_text, 0.08); }
        .okp-library-shelf flowbox.okp-library-grid { padding: 12px 24px 6px 24px; }
        .okp-library-page.is-narrow .okp-library-shelf > .okp-library-shelf-title { margin: 14px 12px 0 12px; }
        .okp-library-page.is-narrow button.okp-library-shelf-link { margin: 10px 4px -6px 4px; }
        .okp-library-page.is-narrow .okp-library-shelf flowbox.okp-library-grid { padding: 10px 12px 4px 12px; }
        .okp-library-lead { padding: 12px 24px 6px 24px; }
        .okp-library-page.is-narrow .okp-library-lead { padding: 10px 12px 4px 12px; }
        button.okp-library-resume { min-width: 32px; min-height: 32px; padding: 0; border: none; border-radius: 16px; background: rgba(0, 0, 0, 0.62); color: #ffffff; box-shadow: none; transition: background-color 140ms ease; }
        button.okp-library-resume:hover { background: rgba(0, 0, 0, 0.82); }
        .is-light button.okp-library-resume:focus-visible, .is-light button.okp-library-side-row:focus-visible, .is-light button.okp-library-shelf-link:focus-visible { outline: 2px solid alpha(@okp_light_focus, 0.85); outline-offset: -2px; }
        .is-dark button.okp-library-resume:focus-visible, .is-dark button.okp-library-side-row:focus-visible, .is-dark button.okp-library-shelf-link:focus-visible { outline: 2px solid alpha(@okp_dark_focus, 0.85); outline-offset: -2px; }
        .is-light .is-chosen .okp-library-cover { outline: 2px solid @okp_light_accent; outline-offset: 2px; }
        .is-dark .is-chosen .okp-library-cover { outline: 2px solid @okp_dark_accent; outline-offset: 2px; }
        .is-light button.okp-library-row.is-chosen { background: @okp_light_selected; }
        .is-dark button.okp-library-row.is-chosen { background: @okp_dark_selected; }
        .is-light .okp-library-panel { border-left: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-library-panel { border-left: 1px solid @okp_dark_border_subtle; }
        .okp-library-crumb-title { font-size: 15px; font-weight: 650; }
        .is-light .okp-library-crumb-title { color: @okp_light_text; }
        .is-dark .okp-library-crumb-title { color: @okp_dark_text; }
        .okp-library-account-label { font-size: 12px; font-weight: 600; padding: 6px 10px 2px 10px; }
        .is-light .okp-library-account-label { color: @okp_light_text_muted; }
        .is-dark .okp-library-account-label { color: @okp_dark_text_muted; }
        menubutton.okp-library-sort > button { min-height: 32px; padding: 0 10px; border-radius: 8px; font-size: 12.5px; font-weight: 500; box-shadow: none; transition: background-color 140ms ease; }
        .okp-library-page.is-narrow menubutton.okp-library-sort > button { min-width: 32px; padding: 0; }
        .is-light menubutton.okp-library-sort > button { background: @okp_light_surface_raised; border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .is-dark menubutton.okp-library-sort > button { background: @okp_dark_surface_raised; border: 1px solid @okp_dark_border_subtle; color: @okp_dark_text; }
        .is-light menubutton.okp-library-sort > button:hover { background: @okp_light_selected; }
        .is-dark menubutton.okp-library-sort > button:hover { background: @okp_dark_selected; }
        .is-light menubutton.okp-library-sort > button:focus-visible { outline: 2px solid alpha(@okp_light_focus, 0.85); outline-offset: 1px; }
        .is-dark menubutton.okp-library-sort > button:focus-visible { outline: 2px solid alpha(@okp_dark_focus, 0.85); outline-offset: 1px; }
        .okp-library-search { min-height: 32px; margin: 0; padding: 0 10px; border-radius: 8px; font-size: 12.5px; }
        .is-light .okp-library-search { background: @okp_light_surface_raised; border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .is-dark .okp-library-search { background: @okp_dark_surface_raised; border: 1px solid @okp_dark_border_subtle; color: @okp_dark_text; }
        .is-light .okp-library-search placeholder { color: alpha(@okp_light_text_muted, 0.92); }
        .is-dark .okp-library-search placeholder { color: alpha(@okp_dark_text_muted, 0.90); }
        .is-light .okp-library-search:focus-within { border-color: @okp_light_focus; }
        .is-dark .okp-library-search:focus-within { border-color: @okp_dark_focus; }
        .okp-library-status { padding: 18px 24px 0 24px; }
        .okp-library-page.is-narrow .okp-library-status { padding: 16px 16px 0 16px; }
        flowbox.okp-library-grid { padding: 18px 24px 24px 24px; }
        .okp-library-page.is-narrow flowbox.okp-library-grid { padding: 16px 16px 24px 16px; }
        flowbox.okp-library-grid > flowboxchild { padding: 0; }
        .okp-library-computer { padding: 24px; }
        .okp-library-page.is-narrow .okp-library-computer { padding: 16px; }
        /* Covers: the picture, or a quiet tile of the same size with a glyph. */
        .okp-library-cover { border-radius: 10px; }
        .is-light .okp-library-cover { background: @okp_light_surface_raised; border: 1px solid @okp_light_border_subtle; box-shadow: 0 2px 8px alpha(@okp_light_text, 0.08); }
        .is-dark .okp-library-cover { background: @okp_dark_surface_raised; border: 1px solid @okp_dark_border_subtle; box-shadow: 0 4px 12px rgba(0, 0, 0, 0.30); }
        .okp-library-cover-placeholder { border-radius: 0; border: none; }
        .is-light .okp-library-cover-placeholder { background: @okp_light_surface_raised; }
        .is-light .okp-library-cover > .okp-library-cover-placeholder { background: alpha(@okp_light_text, 0.08); }
        .is-dark .okp-library-cover-placeholder { background: @okp_dark_surface_raised; }
        .is-light .okp-library-cover-glyph { color: alpha(@okp_light_text_muted, 0.72); }
        .is-dark .okp-library-cover-glyph { color: alpha(@okp_dark_text_muted, 0.72); }
        .okp-library-card-title { margin-top: 8px; font-size: 13px; font-weight: 600; }
        /* List view: 56 px rows on the grid's gutter, the History row's calm density. */
        .okp-library-view-tabs { margin: 0 4px; }
        .okp-library-view-tabs button.okp-view-tab { min-height: 42px; margin-bottom: -1px; font-size: 12.5px; }
        flowbox.okp-library-grid.is-list { padding-top: 10px; }
        button.okp-library-row { min-height: 56px; padding: 0 10px 0 0; border: none; border-radius: 8px; background: transparent; box-shadow: none; }
        .is-light button.okp-library-row:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-library-row:hover { background: alpha(@okp_dark_text, 0.06); }
        .is-light button.okp-library-row:focus-visible { outline: 2px solid alpha(@okp_light_focus, 0.85); outline-offset: -2px; }
        .is-dark button.okp-library-row:focus-visible { outline: 2px solid alpha(@okp_dark_focus, 0.85); outline-offset: -2px; }
        .okp-library-row-thumb { border-radius: 5px; }
        .is-light .okp-library-row-thumb { background: @okp_light_surface_raised; border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-library-row-thumb { background: @okp_dark_surface_raised; border: 1px solid @okp_dark_border_subtle; }
        .okp-library-row-title { font-size: 13.5px; font-weight: 600; }
        .is-light .okp-library-row-title { color: @okp_light_text; }
        .is-dark .okp-library-row-title { color: @okp_dark_text; }
        .okp-library-row-meta { font-size: 12.5px; font-feature-settings: 'tnum'; }
        .is-light .okp-library-row-meta { color: @okp_light_text_muted; }
        .is-dark .okp-library-row-meta { color: @okp_dark_text_muted; }
        progressbar.okp-library-row-progress { min-width: 0; }
        progressbar.okp-library-row-progress trough { min-width: 64px; min-height: 3px; border-radius: 2px; }
        .okp-library-page.is-narrow progressbar.okp-library-row-progress trough { min-width: 40px; }
        progressbar.okp-library-row-progress progress { min-height: 3px; border-radius: 2px; }
        .is-light progressbar.okp-library-row-progress trough { background: alpha(@okp_light_text, 0.12); }
        .is-dark progressbar.okp-library-row-progress trough { background: alpha(@okp_dark_text, 0.16); }
        .is-light progressbar.okp-library-row-progress progress { background: @okp_light_accent; }
        .is-dark progressbar.okp-library-row-progress progress { background: @okp_dark_accent; }
        button.okp-library-icon-btn { min-width: 32px; min-height: 32px; padding: 0; border: none; border-radius: 999px; background: transparent; box-shadow: none; }
        .okp-idle-canvas.is-light button.okp-library-icon-btn { color: @okp_light_text_muted; }
        .okp-idle-canvas.is-dark button.okp-library-icon-btn { color: @okp_dark_text_muted; }
        .okp-idle-canvas.is-light button.okp-library-icon-btn:hover { background: alpha(@okp_light_text, 0.06); color: @okp_light_text; }
        .okp-idle-canvas.is-dark button.okp-library-icon-btn:hover { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_text; }
        button.okp-library-secondary-btn { min-height: 30px; padding: 0 12px; border-radius: 8px; font-size: 12.5px; font-weight: 500; box-shadow: none; transition: background-color 140ms ease; }
        .okp-idle-canvas.is-light button.okp-library-secondary-btn { background: transparent; border: 1px solid @okp_light_border_subtle; color: @okp_light_text_muted; }
        .okp-idle-canvas.is-dark button.okp-library-secondary-btn { background: transparent; border: 1px solid @okp_dark_border_subtle; color: @okp_dark_text_muted; }
        .okp-idle-canvas.is-light button.okp-library-secondary-btn:hover { background: alpha(@okp_light_text, 0.05); color: @okp_light_text; }
        .okp-idle-canvas.is-dark button.okp-library-secondary-btn:hover { background: alpha(@okp_dark_text, 0.07); color: @okp_dark_text; }
        .okp-library-details { padding: 8px 24px 32px 24px; }
        .okp-library-details-title { font-size: 24px; font-weight: 700; }
        .okp-library-details-overview { font-size: 14px; line-height: 1.45; }
        .okp-library-details-section { font-size: 14px; font-weight: 700; margin-top: 6px; }
        button.okp-library-chapter-card { padding: 4px; border-radius: 10px; background: transparent; border: none; box-shadow: none; transition: background-color 140ms ease; }
        .okp-idle-canvas.is-light button.okp-library-chapter-card:hover { background: alpha(@okp_light_text, 0.06); }
        .okp-idle-canvas.is-dark button.okp-library-chapter-card:hover { background: alpha(@okp_dark_text, 0.09); }
        .okp-library-cast-card { padding: 6px 8px; border-radius: 10px; }
        .okp-idle-canvas.is-light .okp-library-cast-card { background: alpha(@okp_light_text, 0.04); }
        .okp-idle-canvas.is-dark .okp-library-cast-card { background: alpha(@okp_dark_text, 0.06); }
        .okp-library-cast-avatar { border-radius: 8px; }
        button.okp-library-primary-btn { min-height: 36px; padding: 0 18px; border-radius: 999px; font-size: 13.5px; font-weight: 700; border: none; box-shadow: none; }
        .okp-idle-canvas.is-light button.okp-library-primary-btn { background: @okp_light_accent; color: @okp_light_on_accent; }
        .okp-idle-canvas.is-dark button.okp-library-primary-btn { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .okp-idle-canvas.is-light button.okp-library-primary-btn:hover { background: @okp_light_accent_hover; }
        .okp-idle-canvas.is-dark button.okp-library-primary-btn:hover { background: @okp_dark_accent_hover; }
        button.okp-library-primary-btn { min-height: 36px; padding: 0 18px; border: none; border-radius: 10px; font-size: 13.5px; font-weight: 600; box-shadow: none; transition: background-color 140ms ease, opacity 140ms ease; }
        .okp-idle-canvas.is-light button.okp-library-primary-btn { background: @okp_light_accent; color: @okp_light_on_accent; }
        .okp-idle-canvas.is-dark button.okp-library-primary-btn { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .okp-idle-canvas.is-light button.okp-library-primary-btn:hover { background: @okp_light_accent_hover; }
        .okp-idle-canvas.is-dark button.okp-library-primary-btn:hover { background: shade(@okp_dark_accent, 0.90); }
        button.okp-library-primary-btn:active { opacity: 0.86; }
        button.okp-library-primary-btn:disabled { opacity: 0.48; }
        .okp-library-input { min-height: 34px; border-radius: 9px; padding: 0 10px; font-size: 13px; }
        .okp-idle-canvas.is-light .okp-library-input { background: @okp_light_canvas; border: 1px solid @okp_light_border_subtle; color: @okp_light_text; }
        .okp-idle-canvas.is-dark .okp-library-input { background: @okp_dark_canvas; border: 1px solid @okp_dark_border_subtle; color: @okp_dark_text; }
        .okp-idle-canvas.is-light .okp-library-input:focus-within { border-color: @okp_light_focus; }
        .okp-idle-canvas.is-dark .okp-library-input:focus-within { border-color: @okp_dark_focus; }
        .okp-library-connecting { padding: 32px; }
";

pub(crate) fn visibility_request(
    show_adult: bool,
    adult_libraries: Vec<String>,
    private: bool,
    viewing: Option<&ViewingPlace>,
) -> Value {
    let mut request = json!({
        "action": "visibility",
        "show_adult": show_adult,
        "check_folders": true,
        "private_libraries": adult_libraries,
        "libraries": true,
        "live": true,
    });
    if private {
        request["private_session"] = Value::Bool(true);
    } else if let Some(viewing) = viewing {
        request["viewing"] = viewing.config();
    }
    request
}

mod live;
mod pages;
mod resumed_queue;
#[cfg(test)]
mod shelf_tests;
mod up_next;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_is_credited_to_its_series_or_its_year() {
        let episode = json!({"series":"Space","season":1,"episode":3,"year":2026});
        assert_eq!(video_credit(&episode).as_deref(), Some("Space · S1 E3"));
        let special = json!({"series":"Space","year":2026});
        assert_eq!(video_credit(&special).as_deref(), Some("Space"));
        assert_eq!(
            video_credit(&json!({"series":null,"year":1968})).as_deref(),
            Some("1968")
        );
        assert_eq!(video_credit(&json!({"title":"Clip"})), None);
    }

    #[test]
    fn among_films_an_episode_goes_by_the_cover_and_name_of_its_series() {
        let episode = json!({"id":"e","title":"Arrival","kind":"Episode","series":"Space",
            "season":2,"episode":1,"year":2022,"duration":5160.0,"position":444.0,
            "artwork":true,"seriesPoster":{"id":"s","artworkTag":"one"}});
        let mut bare = episode.clone();
        bare["id"] = "b".into();
        bare.as_object_mut().unwrap().remove("seriesPoster");
        let shelves = Shelves {
            continuing: vec![episode, bare],
            ..Shelves::default()
        };

        let rows = shelves.continuing.iter();
        let overview: Vec<_> = rows.map(|row| pages::shelf_entry(row, false)).collect();
        assert_eq!(entry_title(&overview[0]), "Space");
        assert_eq!(entry_cover(&overview[0]), Some("s"));
        assert_eq!(library_row_meta(&overview[0]), "S2 E1 · 1 h 26 min");
        let (width, height, _) = card_cover_size(&overview[0]);
        assert_eq!((width, height), (COVER_WIDTH, COVER_HEIGHT));
        // Without a cover of the series its own still is better than nothing, in the same shape.
        assert_eq!(entry_cover(&overview[1]), Some("b"));
        let (width, height, _) = card_cover_size(&overview[1]);
        assert_eq!((width, height), (COVER_WIDTH, COVER_HEIGHT));
        // It plays the episode, and the filter finds it by either name.
        assert_eq!(
            entry_action(&overview[0], false),
            EntryAction::Video("e".into())
        );
        for name in ["space", "arrival"] {
            let found = arrange_entries(&overview, name, LibrarySort::Default);
            assert_eq!(found.len(), 2, "{name}");
        }

        let home = shelves.home(false);
        let covers: Vec<_> = home.iter().map(|movie| movie.cover.as_deref()).collect();
        assert_eq!(covers, [Some("s"), Some("b")]);
        assert_eq!(home[0].id, "e");
    }

    #[test]
    fn the_covers_of_all_libraries_have_one_shape_and_only_music_is_square() {
        let size = |entry: Value| {
            let (width, height, _) = card_cover_size(&entry);
            (width, height)
        };
        let poster = size(json!({"id":"m","kind":"Movie"}));
        assert!(poster.0 < poster.1, "a film has a tall cover: {poster:?}");
        for kind in [
            "Series",
            "Season",
            "Episode",
            "Video",
            "MusicVideo",
            "Photo",
        ] {
            assert_eq!(size(json!({"id":"x","kind":kind})), poster, "{kind}");
            // The shelves of Overview keep the kind one level deeper.
            assert_eq!(size(json!({"video":{"kind":kind}})), poster, "{kind}");
        }
        assert_eq!(
            size(json!({"id":"f","kind":"Folder","folder":true})),
            poster
        );
        for kind in ["MusicAlbum", "MusicArtist", "Audio"] {
            let (width, height) = size(json!({"id":"a","kind":kind}));
            assert_eq!(width, height, "{kind}");
        }
    }

    fn film(id: &str, artwork: bool) -> Value {
        json!({"id": id, "name": id, "kind": "Movie", "artwork": artwork})
    }

    #[test]
    fn a_collection_mostly_without_posters_opens_as_a_list() {
        // 12 of 14 without a poster, as on the real library R5 captured.
        let sparse: Vec<Value> = (0..14).map(|i| film(&format!("m{i}"), i < 2)).collect();
        assert_eq!(library_view_for(&sparse, None), LibraryView::List);
        // Posters for most: a grid.
        let rich: Vec<Value> = (0..14).map(|i| film(&format!("m{i}"), i != 3)).collect();
        assert_eq!(library_view_for(&rich, None), LibraryView::Grid);
        // Exactly half: still a grid; the rule is "more than half missing".
        let half: Vec<Value> = (0..4).map(|i| film(&format!("m{i}"), i < 2)).collect();
        assert_eq!(library_view_for(&half, None), LibraryView::Grid);
        // A poster on the video object counts too.
        let nested = vec![json!({"id": "e", "video": {"artwork": true}})];
        assert_eq!(library_view_for(&nested, None), LibraryView::Grid);
    }

    #[test]
    fn the_users_choice_of_grid_or_list_wins_over_the_default() {
        let sparse: Vec<Value> = (0..5).map(|i| film(&format!("m{i}"), false)).collect();
        assert_eq!(
            library_view_for(&sparse, Some(LibraryView::Grid)),
            LibraryView::Grid
        );
        let rich: Vec<Value> = (0..5).map(|i| film(&format!("m{i}"), true)).collect();
        assert_eq!(
            library_view_for(&rich, Some(LibraryView::List)),
            LibraryView::List
        );
    }

    #[test]
    fn a_list_row_says_year_and_runtime_and_leaves_out_what_is_unknown() {
        assert_eq!(library_runtime(8940.0).as_deref(), Some("2 h 29 min"));
        assert_eq!(library_runtime(2880.0).as_deref(), Some("48 min"));
        assert_eq!(library_runtime(7200.0).as_deref(), Some("2 h"));
        assert_eq!(library_runtime(30.0), None);
        assert_eq!(library_runtime(f64::NAN), None);
        let both = json!({"id": "a", "year": 1968, "video": {"duration": 8940.0}});
        assert_eq!(library_row_meta(&both), "1968 · 2 h 29 min");
        let no_year = json!({"id": "b", "duration": 2880.0});
        assert_eq!(library_row_meta(&no_year), "48 min");
        assert_eq!(library_row_meta(&json!({"id": "c"})), "");
    }

    #[test]
    fn a_folder_caption_tells_how_much_is_inside() {
        let folder = |count: u64, videos: bool| {
            folder_caption(
                &json!({"kind": "Folder", "folder": true, "itemCount": count, "videosOnly": videos}),
            )
        };
        assert_eq!(folder(17, true), "Folder · 17 videos");
        assert_eq!(folder(1, true), "Folder · 1 video");
        assert_eq!(folder(24, false), "Folder · 24 items");
        assert_eq!(folder(0, true), "Folder · Empty");
        assert_eq!(folder_caption(&json!({"kind": "Series"})), "Series");
    }

    fn rows() -> Vec<Value> {
        vec![
            json!({"id":"b","title":"Blade Runner","year":1982,"folder":false,"video":{"id":"b"}}),
            json!({"id":"a","title":"Arrival","year":2016,"folder":false,"video":{"id":"a"}}),
            json!({"id":"c","title":"Casablanca","folder":true,"kind":"BoxSet"}),
            json!({"id":"s","title":"Song","kind":"Audio","folder":false,"artists":["Nina"]}),
        ]
    }

    fn ids(rows: &[Value]) -> Vec<&str> {
        rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn sorting_orders_by_name_and_year_and_keeps_server_order_by_default() {
        let rows = rows();
        assert_eq!(
            ids(&arrange_entries(&rows, "", LibrarySort::Default)),
            ["b", "a", "c", "s"]
        );
        assert_eq!(
            ids(&arrange_entries(&rows, "", LibrarySort::NameAscending)),
            ["a", "b", "c", "s"]
        );
        assert_eq!(
            ids(&arrange_entries(&rows, "", LibrarySort::NameDescending)),
            ["s", "c", "b", "a"]
        );
        assert_eq!(
            ids(&arrange_entries(&rows, "", LibrarySort::YearNewest))[..2],
            ["a", "b"]
        );
        assert_eq!(
            ids(&arrange_entries(&rows, "", LibrarySort::YearOldest))[2..],
            ["b", "a"]
        );
    }

    #[test]
    fn filtering_matches_titles_and_artists_case_insensitively() {
        let rows = rows();
        assert_eq!(
            ids(&arrange_entries(&rows, "  RUNNER ", LibrarySort::Default)),
            ["b"]
        );
        assert_eq!(
            ids(&arrange_entries(&rows, "nina", LibrarySort::Default)),
            ["s"]
        );
        assert!(arrange_entries(&rows, "zzz", LibrarySort::Default).is_empty());
    }

    #[test]
    fn the_filter_shows_what_was_found_deeper_after_the_rows_of_the_page() {
        let deep = found_entry(json!({"id":"d","title":"Blade Take 04","kind":"Video"}));
        let twice = found_entry(json!({"id":"b","title":"Blade Runner","kind":"Movie"}));
        let found = [twice, deep.clone()];
        let shown = filtered_entries(&rows(), "blade", &found, LibrarySort::Default);
        assert_eq!(ids(&shown), ["b", "d"]);
        assert_eq!(
            entry_action(&deep, false),
            EntryAction::Video("d".to_owned())
        );
        let sorted = filtered_entries(&rows(), "blade", &found, LibrarySort::NameDescending);
        assert_eq!(ids(&sorted), ["d", "b"]);
    }

    #[test]
    fn a_dropped_search_lets_its_covers_be_asked_for_again() {
        let entry = |id: &str| found_entry(json!({"id":id,"title":id,"artwork":true}));
        let ids = || ["found", "both", "page"].map(str::to_owned);
        let mut model = Model {
            overview: vec![entry("page")],
            artwork_queue: ids().into(),
            still_queue: ["found".to_owned()].into(),
            requested_art: ids().into(),
            found: Some(Found {
                page: "f".to_owned(),
                query: "ta".to_owned(),
                turn: 1,
                rows: vec![entry("found"), entry("both")],
                searching: false,
                error: None,
            }),
            ..Model::default()
        };
        model.shelves.recent = vec![json!({"id":"both"}), json!({"id":"page"})];
        assert!(model.searches(1) && !model.searches(2));
        model.drop_found();
        assert!(!model.searches(1));
        assert_eq!(model.artwork_queue, ["both", "page"]);
        assert!(model.still_queue.is_empty());
        let kept = HashSet::from(["both", "page"].map(str::to_owned));
        assert_eq!(model.requested_art, kept);
    }

    #[test]
    fn a_local_filter_continues_beyond_the_queue_limit_until_the_final_page() {
        let mut model = Model {
            filter: "river".to_owned(),
            ..Model::default()
        };
        model.path.push(Folder {
            root: "r".to_owned(),
            id: "set".to_owned(),
            title: "Water".to_owned(),
            music: false,
            entries: vec![json!({"id":"1","title":"Sea"})],
            next: Some(FOLDER_READ_AHEAD + 1),
            filter_locally: true,
            partial: Default::default(),
            reload_folder: false,
            loading: false,
            filter: String::new(),
            since: None,
            opened: NEXT_OPENING.fetch_add(1, Ordering::Relaxed),
            stale: false,
        });
        assert!(model.filtering_pages());
        assert!(model.wanted_search().is_none());
        model.filter.clear();
        assert!(!model.filtering_pages());
        model.filter = "r".to_owned();
        assert!(model.filtering_pages());
        model.path[0].next = None;
        assert!(!model.filtering_pages());
    }

    #[test]
    fn a_filter_searches_inside_the_open_folder_once_that_is_listed() {
        let mut model = Model {
            filter: " gtr-osmo ".to_owned(),
            ..Model::default()
        };
        assert!(model.wanted_search().is_none());
        model.path.push(Folder {
            root: "r".to_owned(),
            id: "f".to_owned(),
            title: "Published".to_owned(),
            music: false,
            entries: Vec::new(),
            next: Some(0),
            filter_locally: false,
            partial: Default::default(),
            reload_folder: false,
            loading: true,
            filter: String::new(),
            since: None,
            opened: NEXT_OPENING.fetch_add(1, Ordering::Relaxed),
            stale: false,
        });
        assert!(model.wanted_search().is_none());
        model.path[0].next = None;
        let (page, query, request) = model.wanted_search().unwrap();
        assert_eq!((page.as_str(), query.as_str()), ("f", "gtr-osmo"));
        assert_eq!(
            request,
            json!({"action":"find","root":"r","parent":"f","query":"gtr-osmo"})
        );
        model.path[0].music = true;
        assert!(model.wanted_search().is_none());
        model.path.clear();
        model.overview = rows();
        let (_, _, request) = model.wanted_search().unwrap();
        assert_eq!(
            request,
            json!({"action":"search","browse":true,"query":"gtr-osmo"})
        );
        model.filter = "g".to_owned();
        assert!(model.wanted_search().is_none());
    }

    #[test]
    fn the_toolbar_lists_the_overview_the_collections_and_this_computer() {
        let roots = vec![
            json!({"id":"1","title":"Movies","collection":"movies"}),
            json!({"id":"2","title":"Music","collection":"music"}),
            json!({"title":"No id"}),
        ];
        let entries = toolbar_collections(&roots);
        let names: Vec<&str> = entries.iter().map(|(_, title, _)| title.as_str()).collect();
        assert_eq!(names, ["Overview", "Movies", "Music", "This computer"]);
        assert_eq!(entries[0].0, "");
        assert_eq!(entries[3].0, COMPUTER_ID);
        assert_eq!(entries[2].2, "okp-audio-x-generic-symbolic");
    }

    #[test]
    fn sort_and_a_way_to_filter_survive_every_width_and_state() {
        for narrow in [false, true] {
            for filter_open in [false, true] {
                let parts = toolbar_parts(narrow, filter_open);
                let state = (narrow, filter_open);
                assert!(parts.sort, "{state:?}");
                assert!(parts.filter || parts.filter_toggle, "{state:?}");
                // The name of the page is on the row, unless the field took it.
                assert!(parts.crumb || parts.filter_wide, "{state:?}");
            }
        }
        // 440 px: icon-only Sort, the filter behind its icon.
        let narrow = toolbar_parts(true, false);
        assert!(!narrow.sort_label && !narrow.filter && narrow.filter_toggle);
        // 1280 px: a field, and Sort with its word.
        let wide = toolbar_parts(false, false);
        assert!(wide.filter && wide.sort_label && !wide.filter_toggle);
    }

    #[test]
    fn entries_play_in_the_lane_that_fits_them() {
        let rows = rows();
        assert_eq!(
            entry_action(&rows[0], false),
            EntryAction::Video("b".into())
        );
        assert_eq!(entry_action(&rows[2], false), EntryAction::Open);
        assert_eq!(entry_action(&rows[3], true), EntryAction::Song);
        // A song outside a music album has no Music grant to play from.
        assert_eq!(entry_action(&rows[3], false), EntryAction::None);
        assert_eq!(
            entry_action(&json!({"id":"p1","kind":"Photo","artwork":true}), false),
            EntryAction::Photo
        );
        assert!(is_music_collection(&json!({"collection":"Music"})));
    }

    #[test]
    fn overview_requests_keep_browse_grants_across_shelves() {
        let resume = overview_request("resume");
        let recent = overview_request("recent");
        assert_eq!(resume["action"], "resume");
        assert_eq!(resume["browse"], true);
        assert_eq!(recent["action"], "recent");
        assert_eq!(recent["browse"], true);
    }

    #[test]
    fn visibility_request_carries_adult_and_private_flags() {
        let default = visibility_request(false, Vec::new(), false, None);
        assert_eq!(default["action"], "visibility");
        assert_eq!(default["show_adult"], false);
        assert_eq!(default["libraries"], true);
        assert!(default.get("private_session").is_none());
        assert!(default.get("viewing").is_none());

        let place = ViewingPlace {
            directory: PathBuf::from("/state/ok-player"),
            retention_days: 30,
        };
        let kept = visibility_request(false, Vec::new(), false, Some(&place));
        assert_eq!(
            kept["viewing"],
            json!({"directory":"/state/ok-player","retention_days":30})
        );

        // A private session names no folder: the core opens no file for it.
        let marked = vec!["00000000000000000000000000000906".to_owned()];
        let adult_private = visibility_request(true, marked.clone(), true, Some(&place));
        assert_eq!(adult_private["private_libraries"], json!(marked));
        assert_eq!(adult_private["show_adult"], true);
        assert_eq!(adult_private["private_session"], true);
        assert!(adult_private.get("viewing").is_none());
    }
}
