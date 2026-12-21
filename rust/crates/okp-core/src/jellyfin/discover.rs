//! Session-local shelves. Only rows projected from a server response can
//! authorize playback. Discovery never sends the filters to the server.

use super::{Failure, item, viewing::Viewing};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) const MAX_MOVIES: usize = 8192;
const MAX_METADATA_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Shelf {
    Single,
    History,
    Following,
    Resume,
    Recent,
    Search,
    Lookup,
    Movies(u32),
    Children(uuid::Uuid, uuid::Uuid, u32),
    // Album covers and audio grants must never authorize video commands.
    Music(uuid::Uuid, uuid::Uuid, u32),
    // Songs listed by any other directory, such as a playlist. They keep the
    // server's order and, like Music, only authorize the audio handoff.
    Tracks(uuid::Uuid, uuid::Uuid, u32),
}

struct Page {
    generation: u64,
    rows: Vec<Value>,
    bytes: usize,
    complete: bool,
}

#[derive(Default)]
pub(super) struct Catalogue {
    generation: u64,
    pages: BTreeMap<Shelf, Page>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Options {
    minutes: u32,
    genre: String,
    year: Option<u16>,
    filter: Filter,
    sort: Sort,
    seed: u32,
    keep: Option<String>,
    previous: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Filter {
    #[default]
    All,
    Unseen,
    Favorites,
    Started,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Sort {
    #[default]
    Title,
    Year,
    Shortest,
    Shuffle,
}

pub(super) fn project(row: &Value, browse: bool, visibility: &super::Visibility) -> Option<Value> {
    let mut result = item(row)?;
    if !visibility.permits_poster(row) {
        result["posterHidden"] = true.into();
    }
    if browse {
        if result["posterHidden"] != true {
            super::posters::project_artwork(row, &mut result);
        } else {
            result["artwork"] = false.into();
        }
        if result["kind"] == "Movie" {
            if let Some(key) = movie_key(row) {
                result["movieKey"] = key.into();
            }
            if let Some(container) = row["Container"]
                .as_str()
                .and_then(super::direct::canonical_container)
            {
                result["container"] = container.into();
            }
            let year = result["year"].as_u64().and_then(|y| u16::try_from(y).ok());
            if let Some(label) = crate::local_catalog::film_hint(result["title"].as_str()?, year) {
                result["filmHint"] = label.into();
            }
        }
        super::viewing::add_date(&mut result, row);
        let genres: BTreeSet<_> = row["Genres"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .take(64)
            .collect();
        result["genres"] = json!(genres);
        result["multiple"] = row["MediaSourceCount"]
            .as_u64()
            .is_some_and(|n| n > 1)
            .into();
        result["played"] = (row["UserData"]["Played"] == true).into();
        result["favorite"] = (row["UserData"]["IsFavorite"] == true).into();
        result["backdrop"] = result["backdropTag"].is_string().into();
    }
    Some(result)
}

/// A work is a display group only. Never use it to authorize a stream, transfer
/// a position or establish that two files have the same cut. Require an exact
/// match of all supplied film IDs and year, even if the titles are identical.
fn movie_key(row: &Value) -> Option<String> {
    let ids = &row["ProviderIds"];
    let digits = |id: &str| {
        (1..=12).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_digit())
            && id.bytes().any(|b| b != b'0')
    };
    let imdb = match &ids["Imdb"] {
        Value::Null => "",
        Value::String(s) if s.strip_prefix("tt").is_some_and(digits) => s,
        _ => return None,
    };
    let tmdb = match &ids["Tmdb"] {
        Value::Null => "",
        Value::String(s) if digits(s) => s,
        _ => return None,
    };
    if imdb.is_empty() && tmdb.is_empty() {
        return None;
    }
    let year = row["ProductionYear"].as_u64().unwrap_or_default();
    let key = format!("{imdb}:{tmdb}:{year}");
    Some(crate::sha256sums::sha256_hex(key.as_bytes()))
}

/// Fold only the rows that this view has already authorized. The stored
/// pages retain every individual playback ID.
pub(super) fn group_movies(rows: Vec<Value>) -> Vec<Value> {
    grouped_cards(rows.into_iter().map(Cow::Owned), Some(&Options::default()))
        .into_iter()
        .map(Cow::into_owned)
        .collect()
}

fn grouped_cards<'a>(
    rows: impl IntoIterator<Item = Cow<'a, Value>>,
    options: Option<&Options>,
) -> Vec<Cow<'a, Value>> {
    let mut groups: Vec<Vec<Cow<'a, Value>>> = Vec::new();
    let mut works = HashMap::new();
    for row in rows {
        let index = match row["movieKey"].as_str() {
            Some(key) if row["kind"] == "Movie" => {
                *works.entry(key.to_owned()).or_insert(groups.len())
            }
            _ => groups.len(),
        };
        if index == groups.len() {
            groups.push(Vec::new());
        }
        groups[index].push(row);
    }
    groups
        .into_iter()
        .map(|mut group| {
            if group.len() == 1 {
                return group.pop().unwrap();
            }
            // Prefer a resumable copy, most recently viewed first. For Tonight
            // the main action must still fit the budget. Ties keep server order.
            let lead = if let Some(options) = options {
                group
                    .iter()
                    .enumerate()
                    .rev()
                    .max_by_key(|(_, row)| {
                        (
                            options.fits_time(row),
                            Filter::Started.matches(row),
                            row["played"] == true,
                            row["lastPlayed"].as_u64(),
                        )
                    })
                    .unwrap()
                    .0
            } else {
                0
            };
            let favorite = group.iter().any(|row| row["favorite"] == true);
            let genres = group
                .iter()
                .flat_map(|row| row["genres"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>();
            let genres = json!(genres);
            let mut card = group.remove(lead).into_owned();
            if favorite {
                card["favorite"] = true.into();
            }
            card["genres"] = genres;
            card["copies"] = Value::Array(group.into_iter().map(Cow::into_owned).collect());
            Cow::Owned(card)
        })
        .collect()
}

impl Catalogue {
    pub(super) fn update(
        &mut self,
        shelf: Shelf,
        mut reply: Value,
        viewing: &Viewing,
    ) -> Result<Value, Failure> {
        let complete = reply["nextOffset"].is_null();
        let rows = reply["items"].as_array_mut().ok_or(Failure::InvalidReply)?;
        if shelf != Shelf::Single {
            let mut seen = HashSet::new();
            rows.retain(|row| seen.insert(row["id"].clone()));
        }
        let keep = |key: Shelf| {
            shelf != Shelf::Single
                && key != Shelf::Single
                && key != shelf
                && !matches!((shelf,key), (Shelf::Children(r,p,0),Shelf::Children(a,b,_)) if (r,p)==(a,b))
                && !matches!((shelf,key), (Shelf::Music(r,p,0),Shelf::Music(a,b,_)) if (r,p)==(a,b))
                && !matches!((shelf,key), (Shelf::Tracks(r,p,0),Shelf::Tracks(a,b,_)) if (r,p)==(a,b))
                && !(shelf == Shelf::Movies(0) && matches!(key, Shelf::Movies(_)))
        };
        // Check before evicting anything. An oversized page must not revoke
        // playback of items that are still on screen.
        let bytes = serde_json::to_vec(rows)
            .map_err(|_| Failure::InvalidReply)?
            .len();
        let mut total = bytes;
        let mut movies = if matches!(shelf, Shelf::Movies(_)) {
            rows.len()
        } else {
            0
        };
        for (&key, page) in &self.pages {
            if keep(key) {
                total += page.bytes;
                if matches!(key, Shelf::Movies(_)) {
                    movies += page.rows.len();
                }
            }
        }
        if movies > MAX_MOVIES || total > MAX_METADATA_BYTES {
            return Err(Failure::InvalidReply);
        }
        self.pages.retain(|&key, _| keep(key));
        // A final page can be empty after filtering a denied or duplicate
        // track. Keep the completion marker for the preceding pages.
        if !rows.is_empty()
            || (complete
                && (matches!(shelf, Shelf::Music(r,p,1..) if r != p)
                    || matches!(shelf, Shelf::Tracks(_, _, 1..))))
        {
            self.generation += 1;
            self.pages.insert(
                shelf,
                Page {
                    generation: self.generation,
                    rows: rows.clone(),
                    bytes,
                    complete,
                },
            );
        }
        if matches!(shelf, Shelf::Resume | Shelf::Recent) {
            for row in rows {
                strip_routes(row);
            }
        }
        if shelf == Shelf::History {
            self.refresh_search(&mut reply);
        } else if shelf == Shelf::Search
            && let Some(items) = self.search_items()
        {
            reply["items"] = items;
        }
        if matches!(shelf, Shelf::History | Shelf::Resume | Shelf::Recent) {
            reply["home"] = self.home(viewing);
        }
        Ok(reply)
    }

    fn rows(&self, shelf: Shelf) -> &[Value] {
        self.pages.get(&shelf).map_or(&[], |page| &page.rows)
    }

    /// History has already reconciled this profile's marks with DatePlayed.
    /// Keep Resume as a fallback for servers that omit dates. Resolve each
    /// ID before filtering so a completion supersedes a stale resume point.
    pub(super) fn home(&self, viewing: &Viewing) -> Value {
        let hides = viewing.home_dismissals().unwrap_or_default();
        let hidden = |row: &Value| {
            let Some(id) = row["remoteID"].as_str() else {
                return false;
            };
            let key = row["seriesID"].as_str().unwrap_or(id);
            let when = row["lastPlayed"].as_i64().unwrap_or_default();
            hides.history_hidden(id, when) || hides.shelf_hidden(key, when)
        };
        let mut candidates: Vec<_> = self
            .rows(Shelf::History)
            .iter()
            .chain(self.rows(Shelf::Resume))
            .filter(|row| row["nextEpisode"] != true)
            .collect();
        candidates.sort_by_key(|row| Reverse(row["lastPlayed"].as_u64()));
        let mut latest = HashMap::new();
        let mut shown = HashSet::new();
        let mut continuing = Vec::new();
        let mut works = HashSet::new();
        for row in candidates {
            let id = &row["id"];
            let std::collections::hash_map::Entry::Vacant(entry) = latest.entry(id) else {
                continue;
            };
            entry.insert(row);
            // A fresher history mark may lack provider metadata. Only an
            // exact ID on the current Home shelves can supply that metadata.
            let identity = if row["kind"] == "Movie" && row["movieKey"].is_null() {
                self.rows(Shelf::Resume)
                    .iter()
                    .chain(self.rows(Shelf::Recent))
                    .find(|other| {
                        other["kind"] == "Movie"
                            && other["id"] == *id
                            && other["movieKey"].is_string()
                    })
                    .unwrap_or(row)
            } else {
                row
            };
            let work = identity.get("movieKey").unwrap_or(id);
            if (works.len() < super::PAGE_SIZE || works.contains(work))
                && !hidden(row)
                && row["multiple"] != true
                && Filter::Started.matches(row)
            {
                works.insert(work);
                shown.insert(id);
                let mut title = row.clone();
                if let Some(key) = identity.get("movieKey") {
                    title["movieKey"] = key.clone();
                }
                if title["container"].is_null()
                    && let Some(container) = identity.get("container")
                {
                    title["container"] = container.clone();
                }
                if let Some(key) = row["seriesID"]
                    .as_str()
                    .or_else(|| row["remoteID"].as_str())
                {
                    title["dismissalKey"] = key.into();
                    // Undated Resume rows sort behind every real event.
                    title["dismissalDate"] = row["lastPlayed"].as_i64().unwrap_or(1).max(1).into();
                }
                strip_routes(&mut title);
                continuing.push(title);
            }
        }
        let recent: Vec<_> = self
            .rows(Shelf::Recent)
            .iter()
            .filter(|row| !shown.contains(&row["id"]))
            .filter_map(|row| {
                let badge = latest
                    .get(&row["id"])
                    .copied()
                    .filter(|item| item["kind"] == row["kind"] && item["multiple"] != true);
                let mut title = with_badge(row, badge).into_owned();
                if hidden(&title) {
                    return None;
                }
                strip_routes(&mut title);
                Some(Cow::Owned(title))
            })
            .collect();
        // Continue is already newest first. Keep its chosen ID even when
        // Recently Added contains another copy with its own resume point.
        let rows = continuing.into_iter().map(Cow::Owned).chain(recent);
        let (continuing, recent): (Vec<_>, Vec<_>) = grouped_cards(rows, None)
            .into_iter()
            .partition(|row| shown.contains(&row["id"]));
        json!({"continuing":continuing,"recent":recent})
    }

    /// Retain the raw search page so clearing local marks restores exactly
    /// what the server provided. Never turn an offer into a viewing.
    fn search_items(&self) -> Option<Value> {
        let results = &self.pages.get(&Shelf::Search)?.rows;
        let history = self.pages.get(&Shelf::History);
        let rows = results
            .iter()
            .map(|row| {
                let badge = history.and_then(|page| {
                    page.rows.iter().find(|item| {
                        item["id"] == row["id"]
                            && item["kind"] == row["kind"]
                            && item["multiple"] != true
                            && item["nextEpisode"] != true
                    })
                });
                with_badge(row, badge).into_owned()
            })
            .collect();
        Some(Value::Array(group_movies(rows)))
    }

    pub(super) fn refresh_search(&self, reply: &mut Value) {
        if let Some(items) = self.search_items() {
            reply["searchItems"] = items;
        }
    }

    pub(super) fn row(&self, id: &str) -> Result<&Value, Failure> {
        // Play the same point Home displays when another client advanced
        // the server's item after the last history query.
        if let Some(resume) = self.rows(Shelf::Resume).iter().find(|row| row["id"] == id)
            && let Some(history) = self.rows(Shelf::History).iter().find(|row| row["id"] == id)
            && (history["nextEpisode"] == true
                || resume["lastPlayed"].as_u64() > history["lastPlayed"].as_u64())
        {
            return Ok(resume);
        }
        self.pages
            .iter()
            .filter(|(key, _)| !matches!(key, Shelf::Music(..) | Shelf::Tracks(..)))
            .flat_map(|(_, page)| &page.rows)
            // Folders and photos only grant access to the displayed image.
            .find(|row| row["id"] == id && row["folder"] != true && row["kind"] != "Photo")
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn allows_artwork(&self, id: &str) -> bool {
        if self
            .artwork_row(id)
            .is_some_and(|row| row["posterHidden"] == true)
        {
            return false;
        }
        self.title(id).is_ok()
            || self.pages.iter().any(|(shelf, page)| {
                (matches!(shelf, Shelf::Children(..))
                    || matches!(shelf, Shelf::Music(r, p, _) if r == p))
                    && page
                        .rows
                        .iter()
                        .any(|row| row["id"] == id && row["artwork"] == true)
            })
    }

    /// Build the queue from the whole issued album in the current profile.
    /// Browsing another album only replaces pages under its own (root, album).
    /// A directory outside a Music library, such as a playlist, keeps the
    /// order in which the server listed its songs.
    pub(super) fn music_tracks(
        &self,
        root: uuid::Uuid,
        album: uuid::Uuid,
    ) -> Result<Vec<&Value>, Failure> {
        let pages = self
            .pages
            .range(Shelf::Music(root, album, 0)..=Shelf::Music(root, album, u32::MAX));
        if pages.clone().next().is_none() {
            return self.directory_tracks(root, album);
        }
        if root == album
            || !pages
                .clone()
                .next_back()
                .is_some_and(|(_, page)| page.complete)
        {
            return Err(Failure::InvalidRequest);
        }
        let mut seen = HashSet::new();
        let mut tracks = pages
            .flat_map(|(_, page)| &page.rows)
            .filter(|row| seen.insert(&row["id"]))
            .collect::<Vec<_>>();
        if tracks.is_empty() {
            return Err(Failure::InvalidRequest);
        }
        tracks.sort_by_key(|track| super::libraries::track_order(track));
        Ok(tracks)
    }

    fn directory_tracks(
        &self,
        root: uuid::Uuid,
        parent: uuid::Uuid,
    ) -> Result<Vec<&Value>, Failure> {
        let pages = self
            .pages
            .range(Shelf::Tracks(root, parent, 0)..=Shelf::Tracks(root, parent, u32::MAX));
        if !pages
            .clone()
            .next_back()
            .is_some_and(|(_, page)| page.complete)
        {
            return Err(Failure::InvalidRequest);
        }
        let mut seen = HashSet::new();
        let tracks = pages
            .flat_map(|(_, page)| &page.rows)
            .filter(|row| seen.insert(&row["id"]))
            .collect::<Vec<_>>();
        if tracks.is_empty() {
            return Err(Failure::InvalidRequest);
        }
        Ok(tracks)
    }

    // Viewing progress can come from an older History row, but artwork
    // must use the newest catalogue response, including removal of the tag.
    pub(super) fn artwork_row(&self, id: &str) -> Option<&Value> {
        self.pages
            .values()
            .filter_map(|page| {
                let row = page.rows.iter().find(|row| row["id"] == id)?;
                Some((page.generation, row))
            })
            .max_by_key(|(generation, _)| *generation)
            .map(|(_, row)| row)
    }

    pub(super) fn title(&self, id: &str) -> Result<&str, Failure> {
        self.row(id)?["title"]
            .as_str()
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn forget_history(&mut self) {
        self.pages.remove(&Shelf::History);
        self.pages.remove(&Shelf::Following);
    }

    pub(super) fn folder_only(&self, id: &str) -> bool {
        !self.pages.iter().any(|(shelf, page)| {
            !matches!(
                shelf,
                Shelf::Children(..) | Shelf::Music(..) | Shelf::Tracks(..)
            ) && page.rows.iter().any(|row| row["id"] == id)
        })
    }

    pub(super) fn forget_children(&mut self) {
        self.pages.retain(|shelf, _| {
            !matches!(
                shelf,
                Shelf::Children(..) | Shelf::Music(..) | Shelf::Tracks(..)
            )
        });
    }

    fn movie_cards(&self, options: &Options) -> Vec<Cow<'_, Value>> {
        let mut seen = HashSet::new();
        let badges: HashMap<_, _> = self
            .pages
            .get(&Shelf::History)
            .into_iter()
            .flat_map(|page| &page.rows)
            .filter(|item| item["kind"] == "Movie" && item["multiple"] != true)
            .map(|item| (&item["id"], item))
            .collect();
        // Iterate in server offset order. Pages may overlap after a library
        // refresh, and local sorting must not change the original order.
        let rows = self
            .pages
            .iter()
            .filter(|(key, _)| matches!(key, Shelf::Movies(_)))
            .flat_map(|(_, page)| &page.rows)
            .filter(|&row| seen.insert(&row["id"]))
            .map(|row| with_badge(row, badges.get(&row["id"]).copied()));
        grouped_cards(rows, Some(options))
    }

    pub(super) fn discover(&self, options: Options) -> Value {
        // Count each alternative with the other filters still in force.
        // Never count hidden items, duplicate pages or entries from Home.
        let mut genres = BTreeMap::<&str, usize>::new();
        let mut years = BTreeSet::new();
        let mut scopes = [0usize; 4];
        let mut items = Vec::new();
        let cards = self.movie_cards(&options);
        for row in &cards {
            let tags = row["genres"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let year = row["year"].as_u64().filter(|y| (1..=9999).contains(y));
            if let Some(year) = year {
                years.insert(year);
            }
            let eligible =
                options.fits_time(row) && options.year.is_none_or(|y| year == Some(u64::from(y)));
            let selected = eligible && options.filter.matches(row);
            let mut genre_matches = options.genre.is_empty();
            for tag in tags {
                *genres.entry(tag).or_default() += usize::from(selected);
                genre_matches |= tag == options.genre;
            }
            if eligible && genre_matches {
                for (count, filter) in scopes.iter_mut().zip([
                    Filter::All,
                    Filter::Unseen,
                    Filter::Started,
                    Filter::Favorites,
                ]) {
                    *count += usize::from(filter.matches(row));
                }
                if selected {
                    items.push(row);
                }
            }
        }
        match options.sort {
            Sort::Title => {}
            Sort::Year => items.sort_by_key(|row| Reverse(row["year"].as_u64())),
            Sort::Shortest => items.sort_by(|a, b| remaining(a).total_cmp(&remaining(b))),
            // Stable per-ID keys keep already visible movies in the same
            // relative order when another page arrives or filters change.
            Sort::Shuffle => items.sort_by_cached_key(|row| {
                // Apply the preference after filtering. A pinned title can
                // never bypass the time budget or re-enter from another shelf.
                let id = row["id"].as_str().unwrap_or_default();
                let rank = if options.keep.as_deref() == Some(id) {
                    0
                } else if options.previous.iter().take(3).any(|old| old == id) {
                    2
                } else {
                    1
                };
                let weight = Sha256::new()
                    .chain_update(options.seed.to_le_bytes())
                    .chain_update(id)
                    .finalize();
                (rank, weight)
            }),
        }
        json!({
            "items":items,"genres":genres.keys().collect::<Vec<_>>(),"genreCounts":genres,
            "years":years.into_iter().rev().collect::<Vec<_>>(),
            "scopeCounts":{"all":scopes[0],"unseen":scopes[1],"started":scopes[2],"favorites":scopes[3]}
        })
    }
}

// History-only routes and file proofs do not belong on Home.
fn strip_routes(title: &mut Value) {
    if let Some(fields) = title.as_object_mut() {
        for field in [
            "remoteID",
            "seriesID",
            "verifiedPath",
            "previewFrom",
            "device",
        ] {
            fields.remove(field);
        }
    }
}

/// Keep the original catalogue metadata and authorization. A fresher history
/// observation changes only the displayed badge and eligibility for filters.
fn with_badge<'a>(row: &'a Value, history: Option<&Value>) -> Cow<'a, Value> {
    let Some(history) = history else {
        return Cow::Borrowed(row);
    };
    let runtime = |item: &Value| item["duration"].as_f64().unwrap_or_default();
    if row["multiple"] == true
        || history["lastPlayed"].as_u64() < row["lastPlayed"].as_u64()
        || (runtime(history) - runtime(row)).abs() > 2.0
    {
        return Cow::Borrowed(row);
    }
    let mut projected = row.clone();
    for key in ["played", "position", "progress", "lastPlayed"] {
        projected[key] = history[key].clone();
    }
    Cow::Owned(projected)
}

fn remaining(row: &Value) -> f64 {
    let duration = row["duration"].as_f64().unwrap_or_default();
    let position = row["position"].as_f64().unwrap_or_default();
    if duration <= 0.0 {
        f64::INFINITY
    } else if position < duration {
        duration - position
    } else {
        duration
    }
}

impl Options {
    fn fits_time(&self, row: &Value) -> bool {
        self.minutes == 0
            || (row["played"] != true
                && row["multiple"] != true
                && remaining(row) <= f64::from(self.minutes) * 60.0)
    }
}

impl Filter {
    fn matches(&self, row: &Value) -> bool {
        let played = row["played"] == true;
        let position = row["position"].as_f64().unwrap_or_default();
        let duration = row["duration"].as_f64().unwrap_or_default();
        let started = position > 0.0 && (duration <= 0.0 || position < duration);
        match self {
            Filter::All => true,
            Filter::Favorites => row["favorite"] == true,
            Filter::Unseen => !played && !started,
            Filter::Started => !played && started,
        }
    }
}
