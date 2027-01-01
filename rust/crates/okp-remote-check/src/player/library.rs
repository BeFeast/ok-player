//! Made-up films, series and videos, and a playback without any picture.
use super::Refusal;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const PAGE: usize = 18;
/// 16 by 24 pixels of plain colour.
const PICTURE: &str = "/9j/2wBDAAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAT/wAARCAAYABADAREAAhEAAxEA/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAFBABAAAAAAAAAAAAAAAAAAAAAP/aAAwDAQACAAMAAD8A82dWzmwpOoZjoXKNhSdQy3QuUbCk6h//2Q==";

/// It never opens, so that a phone can show the error.
const BROKEN: &str = "Low Tide";
const FILMS: [(&str, u32, u32); 24] = [
    ("The Paper Lighthouse", 2019, 6420),
    ("Northbound", 2021, 7260),
    ("A Quiet Orbit", 2023, 8100),
    ("Salt and Copper", 2016, 5940),
    ("The Last Tram Home", 2018, 6660),
    ("Glass Harbour", 2020, 7020),
    ("Seven Winters", 2014, 8640),
    ("Paint the River", 2022, 6180),
    ("Small Hours", 2017, 5520),
    ("The Clockmaker’s Garden", 2015, 7380),
    ("Velvet Static", 2024, 6840),
    ("Long Way to Ember", 2013, 9120),
    ("Under a Tin Roof", 2012, 5760),
    ("The Understudy", 2025, 6300),
    ("Marble Weather", 2011, 6960),
    ("Fox on the Ice", 2019, 5400),
    ("Harvest Moon Motel", 2010, 7140),
    ("Kites over Arden", 2020, 6060),
    ("The Borrowed Map", 2023, 7500),
    (BROKEN, 2018, 5820),
    ("Echo Street", 2016, 6720),
    ("Midsummer Engine", 2022, 7680),
    ("An Ordinary Comet", 2021, 6540),
    ("The Orchard Keeper", 2009, 8220),
];
const SHOWS: [(&str, usize); 8] = [
    ("Harbour Lights", 3),
    ("The Night Desk", 2),
    ("Cold Kitchen", 4),
    ("Wren & Daughters", 1),
    ("Signal Hill", 2),
    ("The Cartographers", 3),
    ("Dust Season", 1),
    ("Room for Two", 5),
];
const EPISODES: [&str; 7] = [
    "Arrivals",
    "The Blue Door",
    "What the Tide Left",
    "Old Friends",
    "A Spare Key",
    "Lights Out",
    "Homecoming",
];
const CLIPS: [(&str, &str, u32); 12] = [
    ("I restored a 1960s desk lamp", "Workbench Stories", 1145),
    ("Bread that never fails", "Slow Kitchen", 742),
    ("Why old maps look strange", "Paper Compass", 1310),
    ("A week in a mountain hut", "Outbound", 2215),
    (
        "Building a tiny synth from scratch, part 4: the filter",
        "Voltage & Wood",
        1984,
    ),
    ("The quietest train in the world", "Rail Notes", 968),
    ("Learning to draw hands", "Pencil First", 1533),
    ("How a lighthouse lens works", "Paper Compass", 889),
    ("One pan, five dinners", "Slow Kitchen", 1207),
    ("Sharpening a hand plane", "Workbench Stories", 655),
    ("Night sky from the desert", "Outbound", 3605),
    (
        "Fixing a noisy fan in ten minutes",
        "Workbench Stories",
        611,
    ),
];

/// The same one for every video there is.
pub(super) fn picture(id: Option<&str>) -> Result<Vec<u8>, Refusal> {
    if id.and_then(queue).is_none() {
        return Err(Refusal::new(404, "not_found", "There is no picture."));
    }
    Ok(STANDARD.decode(PICTURE).expect("the picture is base64"))
}

fn video(id: String, title: String, subtitle: &str, seconds: u32, progress: f64) -> Value {
    let mut video = json!({
        "id": id, "type": "video", "title": title, "subtitle": subtitle,
        "duration": f64::from(seconds), "artwork": format!("/v1/artwork?id={id}"),
    });
    if progress > 0.0 {
        video["progress"] = progress.into();
    }
    video
}

fn films() -> Vec<Value> {
    let progress = |index| match index {
        1 => 0.42,
        4 => 0.77,
        _ => 0.0,
    };
    let films = FILMS.iter().enumerate();
    films
        .map(|(index, (title, year, seconds))| {
            let id = format!("film.{index}");
            video(
                id,
                (*title).into(),
                &year.to_string(),
                *seconds,
                progress(index),
            )
        })
        .collect()
}

fn clips() -> Vec<Value> {
    let clips = CLIPS.iter().enumerate();
    clips
        .map(|(index, (title, channel, seconds))| {
            let progress = if index == 2 { 0.3 } else { 0.0 };
            let id = format!("clip.{index}");
            video(id, (*title).into(), channel, *seconds, progress)
        })
        .collect()
}

fn episodes(show: usize, season: usize) -> Vec<Value> {
    let subtitle = format!("{}, season {season}", SHOWS[show].0);
    let episodes = (1_u32..).zip(EPISODES);
    episodes
        .map(|(number, title)| {
            let progress = if (show, season, number) == (0, 1, 3) {
                0.55
            } else {
                0.0
            };
            let id = format!("episode.{show}.{season}.{number}");
            let title = format!("{number}. {title}");
            video(id, title, &subtitle, 2400 + 97 * number, progress)
        })
        .collect()
}

fn all_episodes(show: usize) -> Option<Vec<Value>> {
    let seasons = 1..=SHOWS.get(show)?.1;
    let all = seasons.flat_map(|season| {
        episodes(show, season).into_iter().map(move |mut episode| {
            episode["season"] = season.into();
            episode
        })
    });
    Some(all.collect())
}

fn folder(id: &str, title: &str, source: &str, role: Option<&str>) -> Value {
    let mut folder = json!({"id":id,"type":"folder","source":source,"title":title});
    if let Some(role) = role {
        folder["role"] = role.into();
    }
    folder
}

fn shows() -> Vec<Value> {
    let shows = SHOWS.iter().enumerate();
    shows
        .map(|(index, (title, _))| folder(&format!("show:{index}"), title, "jellyfin", None))
        .collect()
}

/// The list a video plays in, and its place there.
fn queue(id: &str) -> Option<(Vec<Value>, usize)> {
    let mut parts = id.split('.');
    let list = match parts.next()? {
        "film" => films(),
        "clip" => clips(),
        "episode" => {
            let show: usize = parts.next()?.parse().ok()?;
            let season: usize = parts.next()?.parse().ok()?;
            if !(1..=SHOWS.get(show)?.1).contains(&season) {
                return None;
            }
            episodes(show, season)
        }
        _ => return None,
    };
    let index = list.iter().position(|item| item["id"] == id)?;
    Some((list, index))
}

/// What the player offers besides Jellyfin.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum YouTube {
    None,
    SignedOut,
    SignedIn,
}

impl YouTube {
    fn open(self) -> Result<(), Refusal> {
        if self == Self::SignedIn {
            return Ok(());
        }
        Err(Refusal::new(
            503,
            "unavailable",
            "Sign in to YouTube in OK Player on the computer.",
        ))
    }
}

pub(super) fn browse(
    node: Option<&str>,
    cursor: Option<&str>,
    youtube: YouTube,
) -> Result<Value, Refusal> {
    let (title, layout, items) = match node {
        None => {
            let mut items = vec![
                folder(
                    "continue",
                    "Continue watching",
                    "jellyfin",
                    Some("continue"),
                ),
                folder("movies", "Movies", "jellyfin", Some("movies")),
                folder("shows", "TV shows", "jellyfin", Some("shows")),
                // Neither films nor shows, as home videos are.
                folder("tapes", "Family Tapes", "jellyfin", Some("library")),
            ];
            if youtube != YouTube::None {
                let (id, title) = ("subscriptions", "Subscriptions");
                items.push(folder(id, title, "youtube", Some(id)));
                items.push(folder(
                    "later",
                    "Watch later",
                    "youtube",
                    Some("watch_later"),
                ));
            }
            ("OK Player".to_owned(), "list", items)
        }
        Some("continue") => {
            let mut films = films();
            let items = vec![episodes(0, 1).remove(2), films.remove(4), films.remove(1)];
            ("Continue watching".into(), "videos", items)
        }
        Some("movies") => ("Movies".into(), "posters", films()),
        Some("shows") => ("TV shows".into(), "posters", shows()),
        Some("tapes") => (
            "Family Tapes".into(),
            "videos",
            clips().drain(5..8).collect(),
        ),
        Some(node @ ("subscriptions" | "later")) => {
            youtube.open()?;
            let mut clips = clips();
            if node == "later" {
                clips = clips.drain(2..5).collect();
            }
            ("YouTube".into(), "videos", clips)
        }
        Some(node) if node.starts_with("episodes:") => {
            let show = node.trim_start_matches("episodes:").parse().ok();
            let found =
                show.and_then(|show: usize| Some((SHOWS.get(show)?.0, all_episodes(show)?)));
            let (title, items) = found
                .ok_or_else(|| Refusal::new(404, "not_found", "This show is no longer there."))?;
            return Ok(json!({"title":title,"layout":"videos","next":null,"items":items}));
        }
        Some(node) => show(node)
            .ok_or_else(|| Refusal::new(404, "not_found", "This folder is no longer there."))?,
    };
    Ok(page(&title, layout, &items, cursor))
}

fn show(node: &str) -> Option<(String, &'static str, Vec<Value>)> {
    let mut parts = node.strip_prefix("show:")?.split(':');
    let show: usize = parts.next()?.parse().ok()?;
    let (title, seasons) = SHOWS.get(show)?;
    let Some(season) = parts.next() else {
        let season = |n| {
            folder(
                &format!("{node}:{n}"),
                &format!("Season {n}"),
                "jellyfin",
                None,
            )
        };
        return Some((
            (*title).into(),
            "list",
            (1..=*seasons).map(season).collect(),
        ));
    };
    let season = season.parse().ok().filter(|n| (1..=*seasons).contains(n))?;
    Some((format!("Season {season}"), "list", episodes(show, season)))
}

pub(super) fn search(
    source: Option<&str>,
    text: &str,
    cursor: Option<&str>,
    youtube: YouTube,
) -> Result<Value, Refusal> {
    let text = text.to_lowercase();
    let found = |items: Vec<Value>| -> Vec<Value> {
        let word = |value: &Value| value.as_str().unwrap_or_default().to_lowercase();
        let items = items.into_iter();
        items
            .filter(|item| {
                format!("{} {}", word(&item["title"]), word(&item["subtitle"])).contains(&text)
            })
            .collect()
    };
    match source {
        Some("youtube") => {
            youtube.open()?;
            Ok(page("YouTube", "videos", &found(clips()), cursor))
        }
        Some("jellyfin") => {
            let items = [found(shows()), found(films())].concat();
            Ok(page("Movies & TV", "posters", &items, cursor))
        }
        _ => Err(Refusal::bad_request()),
    }
}

fn page(title: &str, layout: &str, items: &[Value], cursor: Option<&str>) -> Value {
    let start = cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
    let start = items.len().min(start);
    let end = items.len().min(start + PAGE);
    let next = (end < items.len()).then(|| end.to_string());
    json!({"title":title,"layout":layout,"next":next,"items":items[start..end]})
}

/// What seems to play.
pub(super) struct Playback {
    item: Option<Value>,
    status: &'static str,
    /// Where it was at `since`. An opening item starts to play then.
    base: f64,
    since: Instant,
    volume: u8,
    muted: bool,
    fullscreen: bool,
    revision: u64,
    message: Option<&'static str>,
    /// An Apple TV finds the episodes of every season, and has no queue of films.
    television: bool,
    answered: HashSet<String>,
    tracks: Tracks,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            item: None,
            status: "idle",
            base: 0.0,
            since: Instant::now(),
            volume: 80,
            muted: false,
            fullscreen: false,
            revision: 1,
            message: None,
            television: false,
            answered: HashSet::new(),
            tracks: Tracks::default(),
        }
    }
}

const SOUNDS: [&str; 3] = ["Russian · Dubbed", "English", "Hebrew"];
const SUBTITLES: [&str; 4] = ["Off", "English", "English · SDH", "Hebrew · עברית"];

/// What an Apple TV says of its tracks. Another sound is on after the film has opened again.
#[derive(Default)]
struct Tracks {
    audio: usize,
    subtitles: usize,
    /// A sound that was chosen, and when it is on.
    pending: Option<(usize, Instant)>,
}

impl Tracks {
    /// The same row of another film has another id.
    fn rows(film: &str, kind: &str, names: &[&str]) -> Vec<Value> {
        let id = |at| format!("{kind}-{at}-{film}");
        let rows = names.iter().enumerate();
        rows.map(|(at, name)| json!({"id":id(at),"name":name}))
            .collect()
    }

    fn document(&mut self, film: &str) -> Value {
        if let Some((sound, when)) = self.pending
            && Instant::now() >= when
        {
            (self.audio, self.pending) = (sound, None);
        }
        let audio = Self::rows(film, "sound", &SOUNDS);
        let subtitles = Self::rows(film, "text", &SUBTITLES);
        json!({
            "audio_on": audio[self.audio]["id"], "subtitles_on": subtitles[self.subtitles]["id"],
            "pending": self.pending.map(|(sound, _)| audio[sound]["id"].clone()),
            "audio": audio, "subtitles": subtitles,
            "note": "1 more is pictures, which this player cannot show", "problem": null,
        })
    }

    /// A row of another film changes nothing.
    fn choose(&mut self, film: &str, id: &str, opening: Duration) {
        let place = |rows: Vec<Value>| rows.iter().position(|row| row["id"] == id);
        if let Some(at) = place(Self::rows(film, "text", &SUBTITLES)) {
            self.subtitles = at;
        } else if let Some(at) = place(Self::rows(film, "sound", &SOUNDS)) {
            self.pending = (at != self.audio).then(|| (at, Instant::now() + opening));
        }
    }
}

/// The titles of every episode run from here to there.
const TITLES: std::ops::Range<f64> = 5.0..45.0;

impl Playback {
    pub(super) fn of(platform: &str) -> Self {
        Self {
            television: platform == "tvos",
            ..Self::default()
        }
    }

    /// The show of the episode that plays, and all its episodes.
    fn show(&self) -> Option<(usize, Vec<Value>)> {
        let id = self.item.as_ref()?["id"].as_str()?;
        let show = id.strip_prefix("episode.")?.split('.').next()?;
        let show = show.parse().ok()?;
        Some((show, all_episodes(show)?))
    }

    /// The id of the button over the titles, while they run.
    fn skip_intro(&mut self) -> Option<String> {
        let position = self.position();
        let (_, episodes) = self.show()?;
        let current = &self.item.as_ref()?["id"];
        let number = episodes.iter().position(|item| item["id"] == *current)?;
        let runs = matches!(self.status, "playing" | "paused") && TITLES.contains(&position);
        runs.then(|| format!("{:016x}", number + 1))
    }

    fn duration(&self) -> f64 {
        let duration = self.item.as_ref().map(|item| &item["duration"]);
        duration.and_then(Value::as_f64).unwrap_or(0.0)
    }

    fn position(&mut self) -> f64 {
        let now = Instant::now();
        if self.status == "opening" && now >= self.since {
            let broken = self
                .item
                .as_ref()
                .is_some_and(|item| item["title"] == BROKEN);
            self.message = broken.then_some("This film could not be opened.");
            self.go(if broken { "error" } else { "playing" }, self.base);
        }
        let mut position = self.base;
        if self.status == "playing" {
            position += now.saturating_duration_since(self.since).as_secs_f64();
            if position >= self.duration() {
                position = self.duration();
                self.go("ended", position);
            }
        }
        position
    }

    fn go(&mut self, status: &'static str, position: f64) {
        (self.status, self.base, self.since) = (status, position, Instant::now());
        self.revision += 1;
    }

    fn open(&mut self, item: Value, resume: bool, opening: Duration) {
        let progress = item["progress"].as_f64().filter(|_| resume).unwrap_or(0.0);
        self.item = Some(item);
        self.tracks = Tracks::default();
        self.message = None;
        self.go("opening", progress * self.duration());
        self.since += opening;
    }

    fn neighbour(&self, step: isize) -> Option<Value> {
        if self.television {
            if self.status == "opening" {
                return None;
            }
            let (_, episodes) = self.show()?;
            let current = &self.item.as_ref()?["id"];
            let index = episodes.iter().position(|item| item["id"] == *current)?;
            return episodes.get(index.checked_add_signed(step)?).cloned();
        }
        let (items, index) = queue(self.item.as_ref()?["id"].as_str()?)?;
        items.get(index.checked_add_signed(step)?).cloned()
    }

    pub(super) fn state(&mut self) -> Value {
        let position = self.position();
        let item = self.item.as_ref().map(|item| {
            json!({"title":item["title"],"subtitle":item["subtitle"],"artwork":item["artwork"]})
        });
        json!({
            "revision": self.revision, "status": self.status, "item": item,
            "position": position, "duration": self.item.as_ref().map(|_| self.duration()),
            "volume": self.volume, "muted": self.muted, "fullscreen": self.fullscreen,
            "can": {
                "seek": matches!(self.status, "playing" | "paused" | "ended"),
                "next": self.neighbour(1).is_some(),
                "previous": self.neighbour(-1).is_some(),
            },
            "message": self.message,
        })
    }

    /// The same with the tracks, the show and the button over its titles, as only an Apple TV has them.
    pub(super) fn state_of_television(&mut self) -> Value {
        let mut state = self.state();
        if let Some((show, _)) = self.show() {
            let current = self.item.as_ref().map(|item| item["id"].clone());
            state["episodes"] = json!({"node":format!("episodes:{show}"),"current":current});
        }
        if let Some(button) = self.skip_intro() {
            state["skip_intro"] = button.into();
        }
        if let Some(film) = self.item.as_ref().and_then(|item| item["id"].as_str()) {
            state["tracks"] = self.tracks.document(film);
        }
        state
    }

    pub(super) fn play(&mut self, body: &Value, opening: Duration) -> Result<Value, Refusal> {
        let id = body["id"].as_str().ok_or_else(Refusal::bad_request)?;
        let resume = match &body["start"] {
            Value::Null => true,
            start if start == "resume" => true,
            start if start == "beginning" => false,
            _ => return Err(Refusal::bad_request()),
        };
        let item = body["item"].as_str().and_then(queue);
        let (mut items, index) =
            item.ok_or_else(|| Refusal::new(404, "not_found", "This video is no longer there."))?;
        if self.answered.insert(id.to_owned()) {
            self.open(items.remove(index), resume, opening);
        }
        Ok(self.state())
    }

    /// A repeated id runs nothing and gets the state.
    pub(super) fn command(&mut self, body: &Value, opening: Duration) -> Result<Value, Refusal> {
        let bad = Refusal::bad_request;
        let id = body["id"].as_str().ok_or_else(bad)?;
        let action = body["action"].as_str().ok_or_else(bad)?;
        let value = &body["value"];
        let number = || value.as_f64().ok_or_else(bad);
        let switch = || value.as_bool().ok_or_else(bad);
        if self.answered.contains(id) {
            return Ok(self.state());
        }
        let position = self.position();
        match action {
            "volume" => self.volume = number()?.clamp(0.0, 100.0).round() as u8,
            "mute" => self.muted = switch()?,
            "fullscreen" => self.fullscreen = switch()?,
            "seek" | "skip" => {
                let from = if action == "skip" { position } else { 0.0 };
                let target = (from + number()?).clamp(0.0, self.duration());
                if self.item.is_some() {
                    let paused = self.status == "paused";
                    self.go(if paused { "paused" } else { "playing" }, target);
                }
            }
            "track" => {
                let id = value.as_str().ok_or_else(bad)?;
                if let Some(film) = self.item.as_ref().and_then(|item| item["id"].as_str()) {
                    self.tracks.choose(film, id, opening);
                }
            }
            "skip_intro" => {
                let id = value.as_str().ok_or_else(bad)?;
                if self.skip_intro().as_deref() == Some(id) {
                    self.go(self.status, TITLES.end);
                }
            }
            "stop" => {
                self.item = None;
                self.go("idle", 0.0);
            }
            "next" | "previous" => {
                let step = if action == "next" { 1 } else { -1 };
                let current = self.item.as_ref().map(|item| item["id"].clone());
                let same = body["from"].is_null() || Some(&body["from"]) == current.as_ref();
                if let Some(item) = self.neighbour(step).filter(|_| same || !self.television) {
                    self.open(item, true, opening);
                }
            }
            "play" | "pause" | "toggle" => {
                let play = action == "play" || action == "toggle" && self.status != "playing";
                if self.item.is_some() {
                    let from = if self.status == "ended" {
                        0.0
                    } else {
                        position
                    };
                    self.go(if play { "playing" } else { "paused" }, from);
                }
            }
            _ => return Err(bad()),
        }
        self.answered.insert(id.to_owned());
        self.revision += 1;
        Ok(self.state())
    }
}
