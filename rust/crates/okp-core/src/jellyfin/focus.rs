//! On-demand credits for an open Direct Play reader. This worker never
//! opens the handoff, reads video bytes or shares a lock with Trickplay.

use super::{Failure, Server, Visibility, field};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use uuid::Uuid;

const MAX_CAST: usize = 10;
const MAX_MOVIES: usize = 256;

type Sources = HashMap<String, Arc<Source>>;

fn sources() -> MutexGuard<'static, Sources> {
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct FocusLease {
    location: String,
    source: Arc<Source>,
}

impl FocusLease {
    pub(super) fn register(
        location: &str,
        server: Weak<Server>,
        item: Uuid,
        item_chapters: bool,
        verified_scenes: bool,
        version: Option<Uuid>,
    ) -> Self {
        let source = Arc::new(Source {
            server,
            item,
            version,
            scenes: OnceLock::new(),
            offline: AtomicBool::new(false),
            item_chapters,
            verified_scenes,
            cache: Mutex::default(),
        });
        sources().insert(location.to_owned(), source.clone());
        super::scout::wake();
        Self {
            location: location.to_owned(),
            source,
        }
    }
}

#[cfg(test)]
pub(super) fn knows(location: &str) -> bool {
    sources().contains_key(location)
}

impl Drop for FocusLease {
    fn drop(&mut self) {
        {
            // The row can be open again already.
            let mut sources = sources();
            let own = |it: &Arc<Source>| Arc::ptr_eq(it, &self.source);
            if sources.get(&self.location).is_some_and(own) {
                sources.remove(&self.location);
            }
        }
        super::scout::wake();
    }
}

/// Whether this computer may work out who is on screen. The viewer decides.
/// Holds for every sign-in of one client and waits for none of its requests.
/// Counts how often it was switched: given at first, so while the count is even.
#[derive(Clone, Default)]
pub struct ScenePermission(Arc<AtomicU64>);

impl ScenePermission {
    /// Taking it back stops a download, the library walk and the work for an
    /// open film. Giving it lets them go on, also for the film that is open.
    pub fn allow(&self, allowed: bool) {
        let mut count = self.switches();
        while count.is_multiple_of(2) != allowed {
            match self.0.compare_exchange_weak(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return super::scout::wake(),
                Err(now) => count = now,
            }
        }
    }

    pub fn is_given(&self) -> bool {
        self.switches().is_multiple_of(2)
    }

    /// Tells «off and on again» from «never touched».
    pub(super) fn switches(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

struct Source {
    server: Weak<Server>,
    item: Uuid,
    // Present only for a stream. A page has nothing on screen yet.
    version: Option<Uuid>,
    // Filled once by the background worker. Empty when nothing can be known.
    scenes: OnceLock<Option<Arc<super::scout::Scenes>>>,
    // The recognizer could not be downloaded yet.
    offline: AtomicBool,
    item_chapters: bool,
    verified_scenes: bool,
    cache: Mutex<Option<Arc<Details>>>,
}

struct Details {
    policy: Weak<Visibility>,
    title: String,
    cast: Vec<Actor>,
    chapters: Vec<Value>,
    /// Per chapter: its place in the server's own list, when the server has a picture of it.
    chapter_pictures: Vec<Option<usize>>,
    summary: Value,
    crew: Vec<Actor>,
}

#[derive(Serialize)]
struct Actor {
    name: String,
    role: Option<String>,
    #[serde(skip)]
    id: Option<Uuid>,
    /// Where each one is, and what is told of it. The hidden folders can be known later.
    #[serde(skip)]
    movies: OnceLock<Vec<(Value, Value)>>,
    #[serde(skip)]
    portrait: OnceLock<String>,
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
/// An open film whose people are not known yet.
pub(super) struct Wanted {
    pub(super) item: Uuid,
    pub(super) version: Uuid,
    source: Arc<Source>,
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
impl Wanted {
    /// Whether this very stream is still open, not only the same film.
    pub(super) fn open(&self) -> bool {
        sources()
            .values()
            .any(|source| Arc::ptr_eq(source, &self.source))
    }
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) fn wanted(server: &Arc<Server>) -> Option<Wanted> {
    sources().values().find_map(|source| {
        let version = source.version?;
        (source.scenes.get().is_none() && source.server.ptr_eq(&Arc::downgrade(server))).then(
            || Wanted {
                item: source.item,
                version,
                source: source.clone(),
            },
        )
    })
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) fn prepared(wanted: &Wanted, scenes: Option<Arc<super::scout::Scenes>>) {
    let _ = wanted.source.scenes.set(scenes);
}

/// A new attempt begins. What the one before has missed may be there again.
#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) fn trying(wanted: &Wanted) {
    wanted.source.offline.store(false, Ordering::Relaxed);
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) fn offline(wanted: &Wanted) {
    wanted.source.offline.store(true, Ordering::Relaxed);
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) fn watching() -> bool {
    sources().values().any(|source| source.version.is_some())
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
pub(super) enum OnScreen {
    Cast(Vec<usize>),
    Preparing,
    Offline,
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
/// Positions in the displayed cast, or why they are not known yet.
pub(super) fn on_screen(location: &str, seconds: f64) -> Option<OnScreen> {
    let source = sources().get(location)?.clone();
    source.version?;
    source.server.upgrade().filter(|server| !server.stopped())?;
    let Some(scenes) = source.scenes.get() else {
        return Some(if source.offline.load(Ordering::Relaxed) {
            OnScreen::Offline
        } else {
            OnScreen::Preparing
        });
    };
    let details = source.cache.lock().ok()?.clone()?;
    let people = scenes.as_ref()?.at(seconds);
    let visible = details
        .cast
        .iter()
        .enumerate()
        .filter(|(_, actor)| actor.id.is_some_and(|id| people.contains(&id)))
        .map(|(index, _)| index)
        .collect();
    Some(OnScreen::Cast(visible))
}

/// Worker only. `actor` indexes the displayed cast after filtering. Other
/// titles obey the same policy as Movies, including when playback started on
/// Home before the user visited Movies.
pub fn focus(location: &str, actor: Option<usize>) -> Option<Value> {
    if actor.is_some_and(|i| i >= MAX_CAST) {
        return None;
    }
    with_movie(location, true, |source, server, policy, details| {
        let mut movies = Vec::new();
        if let Some(index) = actor {
            let entry = details.cast.get(index).ok_or(Failure::InvalidRequest)?;
            if let Some(person) = entry.id {
                if entry.movies.get().is_none() {
                    let matches = source.movies(server, policy, person)?;
                    let _ = entry.movies.set(matches);
                }
                let found = entry.movies.get().ok_or(Failure::InvalidReply)?.iter();
                let open = found.filter(|(place, _)| !policy.folders().hides_row(place));
                movies = open.map(|(_, movie)| movie).collect();
            }
        }
        let mut result = json!({
            "title": details.title, "cast": details.cast, "chapters": details.chapters,
            "otherMovies": movies,
        });
        if source.verified_scenes {
            result["verifiedScenes"] = json!(true);
        }
        Ok(result)
    })
}

/// Worker only. Resolve the index from the already displayed cast. No image
/// request may create or refresh the grant that authorizes it.
pub fn focus_portrait(location: &str, actor: usize) -> Option<String> {
    with_movie(location, false, |_, server, _, details| {
        let entry = if location.starts_with("page:") {
            details.cast.iter().chain(&details.crew).nth(actor)
        } else {
            details.cast.get(actor)
        }
        .ok_or(Failure::InvalidRequest)?;
        let person = entry.id.ok_or(Failure::InvalidRequest)?;
        if let Some(image) = entry.portrait.get() {
            return Ok(image.clone());
        }
        let image = super::artwork(server, &person.simple().to_string(), false)?;
        let _ = entry.portrait.set(image.clone());
        Ok(image)
    })
}

/// Worker only. The JPEG the server keeps of a chapter. `chapter` indexes the chapters as they
/// were told. None when the server has no picture of it.
pub fn chapter_picture(location: &str, chapter: usize) -> Option<Vec<u8>> {
    with_movie(location, false, |source, server, _, details| {
        let place = details
            .chapter_pictures
            .get(chapter)
            .copied()
            .flatten()
            .ok_or(Failure::InvalidRequest)?;
        let path = format!("/Items/{}/Images/Chapter/{place}", source.item.simple());
        let bytes = server.image(&path, false)?;
        super::validate_artwork(&bytes, false)?;
        Ok(bytes)
    })
}

fn with_movie<T>(
    location: &str,
    load: bool,
    project: impl FnOnce(&Source, &Server, &Visibility, &Details) -> Result<T, Failure>,
) -> Option<T> {
    let source = sources().get(location)?.clone();
    let server = source.server.upgrade()?;
    let policy = server.visibility().ok()?;
    let current = || {
        !server.stopped()
            && sources().contains_key(location)
            && server.visibility().is_ok_and(|v| Arc::ptr_eq(&v, &policy))
    };
    if !current() {
        return None;
    }
    // An actor query and a portrait can run together. Hold neither the
    // registry nor the cache lock during a network request.
    let matches = |data: &&Arc<Details>| data.policy.ptr_eq(&Arc::downgrade(&policy));
    let cached = source.cache.lock().ok()?.as_ref().filter(matches).cloned();
    let result = (|| {
        let details = match cached {
            Some(data) => data,
            None if !load => return Err(Failure::InvalidRequest),
            None => {
                let fresh = Arc::new(source.details(&server, &policy)?);
                let mut cache = source.cache.lock().map_err(|_| Failure::Unavailable)?;
                if !current() {
                    return Err(Failure::InvalidRequest);
                }
                // Concurrent first requests must agree on the order of the cast.
                if let Some(existing) = cache.as_ref().filter(matches) {
                    existing.clone()
                } else {
                    *cache = Some(fresh.clone());
                    fresh
                }
            }
        };
        project(&source, &server, &policy, &details)
    })();
    match result {
        Ok(reply) if current() => Some(reply),
        Err(Failure::Expired) => {
            sources().remove(location);
            None
        }
        _ => None,
    }
}

pub(super) fn id(row: &Value) -> Option<Uuid> {
    Uuid::parse_str(row["Id"].as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn label(row: &Value, key: &str) -> Option<String> {
    let text = field(row, key).ok()?.trim();
    Some(text.chars().filter(|c| !c.is_control()).take(300).collect())
}

impl Source {
    fn details(&self, server: &Server, policy: &Arc<Visibility>) -> Result<Details, Failure> {
        let reply = server.get(
            "/Items",
            &[
                ("ids", &self.item.simple().to_string()),
                (
                    "fields",
                    "Overview,People,Chapters,Tags,Genres,CustomRating,ProviderIds,RemoteTrailers,Studios",
                ),
                ("enableImages", "false"),
                ("enableUserData", "false"),
            ],
        )?;
        let row = reply["Items"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| id(row) == Some(self.item)))
            .filter(|row| super::item(row).is_some())
            .ok_or(Failure::InvalidReply)?;
        policy.prepare(server, std::slice::from_ref(row))?;
        if !policy.permits(row) {
            return Err(Failure::InvalidReply);
        }
        let cast = cast(row);
        let (chapters, chapter_pictures) = if self.item_chapters {
            chapters(row)
        } else {
            Default::default()
        };
        Ok(Details {
            policy: Arc::downgrade(policy),
            title: label(row, "Name").ok_or(Failure::InvalidReply)?,
            cast,
            summary: summary(row),
            crew: crew(row),
            chapters,
            chapter_pictures,
        })
    }

    fn movies(
        &self,
        server: &Server,
        policy: &Visibility,
        person: Uuid,
    ) -> Result<Vec<(Value, Value)>, Failure> {
        let reply = server.get(
            "/Items",
            &[
                ("personIds", &person.simple().to_string()),
                ("personTypes", "Actor"),
                ("includeItemTypes", "Movie"),
                ("recursive", "true"),
                ("collapseBoxSetItems", "false"),
                ("fields", "Tags,Genres,CustomRating,ParentId"),
                ("enableImages", "false"),
                ("enableUserData", "false"),
                ("limit", &MAX_MOVIES.to_string()),
            ],
        )?;
        let mut seen = HashSet::from([self.item]);
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        policy.prepare_rows(
            server,
            rows.iter().take(MAX_MOVIES).filter(|row| {
                row["Type"] == "Movie" && row["IsFolder"] != true && id(row) != Some(self.item)
            }),
        )?;
        Ok(rows
            .iter()
            .take(MAX_MOVIES)
            .filter(|row| row["Type"] == "Movie" && row["IsFolder"] != true && policy.permits(row))
            .filter_map(|row| {
                let title = label(row, "Name")?;
                let place = json!({"Id":row["Id"], "ParentId":row["ParentId"]});
                let movie = json!({"title":title, "year":row["ProductionYear"].as_i64()});
                seen.insert(id(row)?).then_some((place, movie))
            })
            .collect())
    }
}

fn cast(row: &Value) -> Vec<Actor> {
    row["People"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|person| person["Type"] == "Actor")
        .filter_map(|person| {
            Some(Actor {
                name: label(person, "Name")?,
                role: label(person, "Role"),
                id: id(person),
                movies: OnceLock::new(),
                portrait: OnceLock::new(),
            })
        })
        .take(MAX_CAST)
        .collect()
}

#[cfg_attr(not(feature = "faces"), allow(dead_code))]
/// The displayed cast members whose portraits can be compared.
pub(super) fn actors(row: &Value) -> Vec<Uuid> {
    cast(row).into_iter().filter_map(|actor| actor.id).collect()
}

/// The chapters as they are told, and where the picture of each one is.
fn chapters(row: &Value) -> (Vec<Value>, Vec<Option<usize>>) {
    let mut markers: Vec<_> = row["Chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(place, chapter)| {
            let ticks = chapter["StartPositionTicks"].as_u64()?;
            if row["RunTimeTicks"]
                .as_u64()
                .is_some_and(|end| end > 0 && ticks >= end)
            {
                return None;
            }
            let picture = field(chapter, "ImageTag").is_ok().then_some(place);
            Some((ticks, label(chapter, "Name")?, picture))
        })
        .take(512)
        .collect();
    markers.sort_by_key(|&(ticks, ..)| ticks);
    markers.dedup_by_key(|(ticks, ..)| *ticks);
    markers
        .into_iter()
        .map(|(ticks, name, picture)| {
            let chapter = json!({"name":name, "startSeconds":ticks as f64 / 10_000_000.0});
            (chapter, picture)
        })
        .unzip()
}

fn summary(row: &Value) -> Value {
    let mut links = vec![];
    for (key, site, prefix) in [
        ("Imdb", "IMDb", "https://www.imdb.com/title/"),
        ("Tmdb", "TMDB", "https://www.themoviedb.org/movie/"),
        ("Tvdb", "TheTVDB", "https://thetvdb.com/dereferrer/movie/"),
    ] {
        // These are addresses of films. An episode has another number on each of these sites.
        let Some(id) = row["ProviderIds"][key]
            .as_str()
            .filter(|_| row["Type"] == "Movie")
        else {
            continue;
        };
        let digits = if key == "Imdb" {
            id.strip_prefix("tt").unwrap_or_default()
        } else {
            id
        };
        if (1..=12).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()) {
            links.push(json!({"name":site,"url":format!("{prefix}{id}")}));
        }
    }
    let score = |key: &str, max: f64| row[key].as_f64().filter(|v| (0.0..=max).contains(v));
    let studios: Vec<_> = row["Studios"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|studio| label(studio, "Name"))
        .take(3)
        .collect();
    json!({"overview":row["Overview"].as_str().map(str::trim).filter(|text| !text.is_empty()),
        "links":links,"studios":studios,"trailers":trailers(row),"certificate":label(row,"OfficialRating"),
        "community":score("CommunityRating",10.),"critic":score("CriticRating",100.)})
}

/// Only plain YouTube videos, which the player opens itself. The address is
/// rebuilt from the video ID, so nothing else in the metadata can be opened.
fn trailers(row: &Value) -> Vec<Value> {
    let mut seen = HashSet::new();
    row["RemoteTrailers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|trailer| {
            let video = crate::youtube_access::youtube_video_id(trailer["Url"].as_str()?)?;
            seen.insert(video.clone()).then(|| {
                json!({"video":video,"name":label(trailer, "Name"),
                    "url":format!("https://www.youtube.com/watch?v={video}")})
            })
        })
        .take(8)
        .collect()
}

fn crew(row: &Value) -> Vec<Actor> {
    row["People"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| {
            matches!(
                p["Type"].as_str(),
                Some("Director" | "Writer" | "Composer" | "Producer")
            )
        })
        .filter_map(|p| {
            Some(Actor {
                name: label(p, "Name")?,
                role: label(p, "Type"),
                id: id(p),
                movies: OnceLock::new(),
                portrait: OnceLock::new(),
            })
        })
        .take(12)
        .collect()
}

pub(super) fn page(
    server: &Arc<Server>,
    item: Uuid,
    chapters: bool,
) -> Result<(FocusLease, Value), Failure> {
    let key = format!("page:{}", Uuid::new_v4());
    let lease = FocusLease::register(&key, Arc::downgrade(server), item, chapters, false, None);
    let source = sources().get(&key).cloned().ok_or(Failure::Unavailable)?;
    let policy = server.visibility()?;
    let details = Arc::new(source.details(server, &policy)?);
    let mut page = details.summary.clone();
    page["cast"] = json!(details.cast);
    page["crew"] = json!(details.crew);
    page["director"] = json!(
        details
            .crew
            .iter()
            .find(|p| p.role.as_deref() == Some("Director"))
            .map(|p| &p.name)
    );
    page["chapters"] = json!(details.chapters);
    page["chapterPictures"] = json!(details.chapter_pictures.iter().any(Option::is_some));
    page["key"] = json!(key);
    *source.cache.lock().map_err(|_| Failure::Unavailable)? = Some(details);
    Ok((lease, json!({"details":page})))
}
