//! Session-local shelves. Only rows projected from a server response can
//! authorize playback. Discovery never sends the filters to the server.

use super::{Failure, hidden_folders::HiddenFolders, item, libraries::Reader, viewing::Viewing};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

pub(super) const MAX_MOVIES: usize = 8192;
pub(super) const MAX_METADATA_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Shelf {
    Single,
    History,
    Following,
    Resume,
    Recent,
    /// The films among what was added last.
    NewFilms,
    /// What came to each library: see [`super::fresh`].
    Fresh,
    Search,
    Lookup,
    Related,
    Movies(u32),
    Children(uuid::Uuid, uuid::Uuid, u32),
    /// What the last search inside an open folder found, at any depth.
    Found(uuid::Uuid, uuid::Uuid),
    // Album covers and audio grants must never authorize video commands.
    // Each reader of a library has its albums; songs are always under `Reader::Viewer`.
    Music(uuid::Uuid, uuid::Uuid, Reader, u32),
    // Songs listed by any other directory, such as a playlist. They keep the
    // server's order and, like Music, only authorize the audio handoff.
    Tracks(uuid::Uuid, uuid::Uuid, u32),
    /// The titles whose page was opened, as they were listed then. What listed them decides whether
    /// they are still open: see [`Catalogue::copies`].
    Opened,
    /// Rows a paired phone was given or chose, copies like the ones above. Last, so that a row the
    /// window lists itself always wins.
    Offered,
}

/// The folders that listed a title, each under its library.
#[derive(Clone)]
pub(super) struct Source {
    folder_only: bool,
    folders: HashSet<(uuid::Uuid, uuid::Uuid)>,
    /// The server listed it without its folder, and may not list it any more: something that it could
    /// be in was refused since.
    unsure: bool,
}

impl Source {
    /// A title that was listed in `folder`, or by a search of everything, which does not say where
    /// it is.
    pub(super) fn listed(folder: Option<(uuid::Uuid, uuid::Uuid)>) -> Self {
        Self {
            folder_only: true,
            folders: folder.into_iter().collect(),
            unsure: false,
        }
    }

    pub(super) fn touches(&self, closed: &HashSet<(uuid::Uuid, uuid::Uuid)>) -> bool {
        !self.folders.is_disjoint(closed)
    }

    pub(super) fn is_unsure(&self) -> bool {
        self.unsure
    }

    /// These folders are closed. Whether the title `id` is still open to the account: through
    /// another folder that listed it then, or through whatever lists it now.
    pub(super) fn survives(
        &mut self,
        closed: &HashSet<(uuid::Uuid, uuid::Uuid)>,
        catalogue: &Catalogue,
        id: &str,
    ) -> bool {
        self.folders.retain(|folder| !closed.contains(folder));
        if self.folder_only && self.folders.is_empty() {
            if catalogue.listed(id, |_| true).is_err() {
                return false;
            }
            *self = catalogue.source(id);
        }
        true
    }
}

struct Page {
    generation: u64,
    rows: Vec<Value>,
    identities: HashMap<String, MovieIdentity>,
    bytes: usize,
    complete: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MovieIdentity {
    imdb: Option<String>,
    tmdb: Option<String>,
    year: Option<u64>,
}

impl MovieIdentity {
    pub(super) fn from_row(row: &Value) -> Option<Self> {
        let ids = row["ProviderIds"].as_object()?;
        let digits = |id: &str| {
            (1..=12).contains(&id.len())
                && id.bytes().all(|b| b.is_ascii_digit())
                && id.bytes().any(|b| b != b'0')
        };
        let mut imdb: Option<String> = None;
        let mut tmdb: Option<String> = None;
        for (name, value) in ids {
            if name.eq_ignore_ascii_case("imdb") {
                match value {
                    Value::Null => {}
                    Value::String(raw) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed.len() <= 2
                            || !trimmed.is_char_boundary(2)
                            || !trimmed[..2].eq_ignore_ascii_case("tt")
                            || !digits(&trimmed[2..])
                        {
                            return None;
                        }
                        let normalized = format!("tt{}", &trimmed[2..]);
                        if imdb
                            .as_ref()
                            .is_some_and(|existing| existing != &normalized)
                        {
                            return None;
                        }
                        imdb = Some(normalized);
                    }
                    _ => return None,
                }
            } else if name.eq_ignore_ascii_case("tmdb") {
                match value {
                    Value::Null => {}
                    Value::String(raw) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if !digits(trimmed) {
                            return None;
                        }
                        let normalized = trimmed.trim_start_matches('0').to_owned();
                        if tmdb
                            .as_ref()
                            .is_some_and(|existing| existing != &normalized)
                        {
                            return None;
                        }
                        tmdb = Some(normalized);
                    }
                    _ => return None,
                }
            }
        }
        if imdb.is_none() && tmdb.is_none() {
            return None;
        }
        let year = row["ProductionYear"]
            .as_u64()
            .filter(|y| (1..=9999).contains(y));
        Some(Self { imdb, tmdb, year })
    }

    pub(super) fn key(&self) -> String {
        let imdb = self.imdb.as_deref().unwrap_or("");
        let tmdb = self.tmdb.as_deref().unwrap_or("");
        let year = self.year.unwrap_or_default();
        let key = format!("{imdb}:{tmdb}:{year}");
        crate::sha256sums::sha256_hex(key.as_bytes())
    }

    pub(super) fn compatible(&self, other: &Self) -> bool {
        if self.year.is_some() && other.year.is_some() && self.year != other.year {
            return false;
        }
        if self.imdb.is_some() && other.imdb.is_some() && self.imdb != other.imdb {
            return false;
        }
        if self.tmdb.is_some() && other.tmdb.is_some() && self.tmdb != other.tmdb {
            return false;
        }
        (self.imdb.is_some() && self.imdb == other.imdb)
            || (self.tmdb.is_some() && self.tmdb == other.tmdb)
    }

    pub(super) fn merge(&mut self, other: &Self) {
        if self.imdb.is_none() {
            self.imdb = other.imdb.clone();
        }
        if self.tmdb.is_none() {
            self.tmdb = other.tmdb.clone();
        }
        if self.year.is_none() {
            self.year = other.year;
        }
    }
}

#[derive(Default)]
pub(super) struct Catalogue {
    /// Not shown until they are read again: see [`Self::doubt_shelves`].
    doubted: std::collections::BTreeSet<Shelf>,
    generation: u64,
    pages: BTreeMap<Shelf, Page>,
    /// Where the rows of [`Shelf::Opened`] and [`Shelf::Offered`] come from: a copy opens a title
    /// only as long as what listed it does.
    copies: HashMap<String, Source>,
    /// What is in one of these stays on its shelf, and is neither shown nor opened from there.
    folders: Arc<HiddenFolders>,
    /// The set of hidden folders that Recently Added was filled up for.
    recent_for: u64,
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
    project_with_identity(row, browse, visibility).map(|(value, _)| value)
}

pub(super) fn project_with_identity(
    row: &Value,
    browse: bool,
    visibility: &super::Visibility,
) -> Option<(Value, Option<MovieIdentity>)> {
    let mut result = item(row)?;
    visibility.folders().place(row);
    let mut identity = None;
    if !visibility.permits_poster(row) {
        result["posterHidden"] = true.into();
    }
    if browse {
        if result["posterHidden"] != true {
            super::posters::project_artwork(row, &mut result);
            if let Some(poster) = super::posters::series_poster(row, visibility) {
                result["seriesPoster"] = poster;
            }
        } else {
            result["artwork"] = false.into();
        }
        if result["kind"] == "Movie" {
            if let Some(movie_id) = MovieIdentity::from_row(row) {
                result["movieKey"] = movie_id.key().into();
                identity = Some(movie_id);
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
        if let Some(rating) = row["CommunityRating"].as_f64().filter(|r| *r > 0.0) {
            result["rating"] = rating.into();
        }
        if row["Type"] == "Episode"
            && let Some(show) = row["SeriesId"].as_str()
            && let Ok(show) = uuid::Uuid::parse_str(show)
        {
            result["show"] = show.simple().to_string().into();
        }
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
        let data = &row["UserData"];
        if data["Played"] != true
            && data["PlaybackPositionTicks"]
                .as_u64()
                .is_some_and(|ticks| ticks > 0)
            && let Some(edition) = super::tv_resume::listed_edition(row)
        {
            result["positionEdition"] = edition.into();
        }
        result["played"] = (data["Played"] == true).into();
        result["favorite"] = (row["UserData"]["IsFavorite"] == true).into();
        result["backdrop"] = result["backdropTag"].is_string().into();
    }
    Some((result, identity))
}

/// Fold only the rows that this view has already authorized. The stored
/// pages retain every individual playback ID.
fn grouped_cards<'a>(
    rows: impl IntoIterator<Item = Cow<'a, Value>>,
    options: Option<&Options>,
    identities: &HashMap<&str, &MovieIdentity>,
) -> Vec<Cow<'a, Value>> {
    enum GroupKey {
        Identity(MovieIdentity),
        Key,
        Unique,
    }

    let mut groups: Vec<(GroupKey, Vec<Cow<'a, Value>>)> = Vec::new();
    let mut by_imdb: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_tmdb: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();

    for row in rows {
        let index = if row["kind"] == "Movie" {
            if let Some(identity) = row["id"]
                .as_str()
                .and_then(|id| identities.get(id).copied())
            {
                let mut candidates = Vec::new();
                if let Some(imdb) = &identity.imdb
                    && let Some(indices) = by_imdb.get(imdb)
                {
                    candidates.extend(indices.iter().copied());
                }
                if let Some(tmdb) = &identity.tmdb
                    && let Some(indices) = by_tmdb.get(tmdb)
                {
                    for &idx in indices {
                        if !candidates.contains(&idx) {
                            candidates.push(idx);
                        }
                    }
                }
                candidates.retain(|&idx| {
                    matches!(&groups[idx].0, GroupKey::Identity(existing) if existing.compatible(identity))
                });
                if candidates.len() == 1 {
                    let idx = candidates[0];
                    if let GroupKey::Identity(existing) = &mut groups[idx].0 {
                        let had_imdb = existing.imdb.is_some();
                        let had_tmdb = existing.tmdb.is_some();
                        existing.merge(identity);
                        if !had_imdb && let Some(imdb) = &existing.imdb {
                            by_imdb.entry(imdb.clone()).or_default().push(idx);
                        }
                        if !had_tmdb && let Some(tmdb) = &existing.tmdb {
                            by_tmdb.entry(tmdb.clone()).or_default().push(idx);
                        }
                    }
                    idx
                } else {
                    let idx = groups.len();
                    if let Some(imdb) = &identity.imdb {
                        by_imdb.entry(imdb.clone()).or_default().push(idx);
                    }
                    if let Some(tmdb) = &identity.tmdb {
                        by_tmdb.entry(tmdb.clone()).or_default().push(idx);
                    }
                    groups.push((GroupKey::Identity(identity.clone()), Vec::new()));
                    idx
                }
            } else if let Some(key) = row["movieKey"].as_str() {
                if let Some(&idx) = by_key.get(key) {
                    idx
                } else {
                    let idx = groups.len();
                    by_key.insert(key.to_owned(), idx);
                    groups.push((GroupKey::Key, Vec::new()));
                    idx
                }
            } else {
                let idx = groups.len();
                groups.push((GroupKey::Unique, Vec::new()));
                idx
            }
        } else {
            let idx = groups.len();
            groups.push((GroupKey::Unique, Vec::new()));
            idx
        };
        groups[index].1.push(row);
    }
    groups
        .into_iter()
        .map(|(group_key, mut group)| {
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
            let fallback_year = group
                .iter()
                .find_map(|row| row["year"].as_u64().filter(|y| (1..=9999).contains(y)));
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
            if card["year"].is_null()
                && let Some(year) = fallback_year
            {
                card["year"] = year.into();
            }
            if let GroupKey::Identity(identity) = group_key {
                card["movieKey"] = identity.key().into();
            }
            card["genres"] = genres;
            card["copies"] = Value::Array(group.into_iter().map(Cow::into_owned).collect());
            Cow::Owned(card)
        })
        .collect()
}

/// Whether the user took this row off Home and has not watched it since.
pub(super) fn dismissed(hides: &crate::watch_activity::RemoteDismissals, row: &Value) -> bool {
    let Some(id) = row["remoteID"].as_str() else {
        return false;
    };
    let key = row["seriesID"].as_str().unwrap_or(id);
    let when = row["lastPlayed"].as_i64().unwrap_or_default();
    hides.history_hidden(id, when) || hides.shelf_hidden(key, when)
}

impl Catalogue {
    /// Empty, for the policy that these folders belong to.
    pub(super) fn within(folders: &Arc<HiddenFolders>) -> Self {
        Self {
            folders: Arc::clone(folders),
            ..Self::default()
        }
    }

    /// Whether the title is in a folder that hides it.
    pub(super) fn is_hidden(&self, row: &Value) -> bool {
        row["id"].as_str().is_some_and(|id| self.folders.hides(id))
    }

    /// The first check can fail after Home has received server and local history.
    pub(super) fn home_locations(&self) -> Vec<Value> {
        [
            Shelf::Resume,
            Shelf::Recent,
            Shelf::NewFilms,
            Shelf::History,
        ]
        .into_iter()
        .flat_map(|shelf| self.rows(shelf).iter().take(super::PAGE_SIZE))
        .filter_map(|row| self.folders.location(row["id"].as_str()?))
        .collect()
    }

    /// Whether a title that Home was given is hidden by now.
    pub(super) fn hides_on_home(&self) -> bool {
        [
            Shelf::Resume,
            Shelf::Recent,
            Shelf::NewFilms,
            Shelf::History,
        ]
        .into_iter()
        .any(|shelf| self.rows(shelf).iter().any(|row| self.is_hidden(row)))
    }

    /// A library is closed. The shelves have titles of all libraries, and nobody knows which of them
    /// were in that one: they are shown again once they are read again. Who asks for one of these
    /// titles still hears from the server whether it is open elsewhere.
    pub(super) fn doubt_shelves(&mut self) {
        let shelves = [
            Shelf::Resume,
            Shelf::Recent,
            Shelf::NewFilms,
            Shelf::History,
            Shelf::Fresh,
            Shelf::Search,
            Shelf::Lookup,
        ];
        let movies = self.pages.keys().copied();
        let movies = movies.filter(|shelf| matches!(shelf, Shelf::Movies(_)));
        self.doubted.extend(movies.chain(shelves));
    }

    /// Recently Added is read, and lists enough that this set does not hide.
    pub(super) fn fills_recent(&mut self, set: u64) {
        self.recent_for = set;
    }

    /// Whether Recently Added has gaps, because this set hides what it listed. Reading it for this set
    /// ends that, however much it lists then.
    pub(super) fn recent_has_gaps(&self, set: u64) -> bool {
        let mut rows = self
            .rows(Shelf::Recent)
            .iter()
            .chain(self.rows(Shelf::NewFilms));
        self.recent_for != set && rows.any(|row| self.is_hidden(row))
    }

    /// The page of a title is open, and opens it from now on, also when a folder hides it later.
    pub(super) fn open_page(&mut self, id: &str, viewing: &Viewing) -> Result<(), Failure> {
        let opened = (self.row(id)?.clone(), self.source(id));
        self.keep_copies(Shelf::Opened, vec![opened], 241, viewing)
    }

    pub(super) fn update(
        &mut self,
        shelf: Shelf,
        reply: Value,
        viewing: &Viewing,
    ) -> Result<Value, Failure> {
        self.update_with_identities(shelf, reply, HashMap::new(), viewing)
    }

    /// A retry adds artwork to a previously issued page. It must not renew
    /// any old row or remove later pages, even when the offset is zero.
    pub(super) fn add_set_covers(
        &mut self,
        (root, parent, offset): (uuid::Uuid, uuid::Uuid, u32),
        nodes: &[Value],
    ) -> Result<(), Failure> {
        let covers: Vec<_> = nodes
            .iter()
            .filter(|node| node["artwork"] == true)
            .cloned()
            .collect();
        if covers.is_empty() {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&covers)
            .map_err(|_| Failure::InvalidReply)?
            .len();
        if bytes + self.pages.values().map(|page| page.bytes).sum::<usize>() > MAX_METADATA_BYTES {
            return Err(Failure::InvalidReply);
        }
        self.generation += 1;
        let page = self
            .pages
            .entry(Shelf::Children(root, parent, offset))
            .or_insert_with(|| Page {
                generation: self.generation,
                rows: Vec::new(),
                identities: HashMap::new(),
                bytes: 0,
                complete: true,
            });
        page.bytes += bytes;
        page.rows.extend(covers);
        Ok(())
    }

    pub(super) fn update_with_identities(
        &mut self,
        shelf: Shelf,
        mut reply: Value,
        mut identities: HashMap<String, MovieIdentity>,
        viewing: &Viewing,
    ) -> Result<Value, Failure> {
        let complete = reply["nextOffset"].is_null();
        let rows = reply["items"].as_array_mut().ok_or(Failure::InvalidReply)?;
        if shelf != Shelf::Single {
            let mut seen = HashSet::new();
            rows.retain(|row| seen.insert(row["id"].clone()));
            identities.retain(|id, _| seen.contains(&Value::String(id.clone())));
        }
        let keep = |key: Shelf| {
            shelf != Shelf::Single
                && key != Shelf::Single
                && key != shelf
                && !matches!((shelf,key), (Shelf::Children(r,p,0),Shelf::Children(a,b,_)) if (r,p)==(a,b))
                && !matches!((shelf,key), (Shelf::Music(r,p,who,0),Shelf::Music(a,b,other,_)) if (r,p,who)==(a,b,other))
                && !matches!((shelf,key), (Shelf::Tracks(r,p,0),Shelf::Tracks(a,b,_)) if (r,p)==(a,b))
                && !(shelf == Shelf::Movies(0) && matches!(key, Shelf::Movies(_)))
                && !matches!((shelf, key), (Shelf::Found(..), Shelf::Found(..)))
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
        if shelf == Shelf::Single {
            self.copies.clear();
        }
        // A final page can be empty after filtering a denied or duplicate
        // track. Keep the completion marker for the preceding pages.
        if !rows.is_empty()
            || (complete
                && (matches!(shelf, Shelf::Music(r,p,_,1..) if r != p)
                    || matches!(shelf, Shelf::Tracks(_, _, 1..))))
        {
            self.generation += 1;
            self.doubted.remove(&shelf);
            self.pages.insert(
                shelf,
                Page {
                    generation: self.generation,
                    rows: rows.clone(),
                    identities,
                    bytes,
                    complete,
                },
            );
        }
        if matches!(shelf, Shelf::Resume | Shelf::Recent | Shelf::NewFilms) {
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
        } else if shelf == Shelf::Lookup
            && let Some(items) = self.lookup_items()
        {
            reply["items"] = items;
        }
        // An open folder shows itself what is in it.
        if !matches!(
            shelf,
            Shelf::Children(..)
                | Shelf::Found(..)
                | Shelf::Music(..)
                | Shelf::Tracks(..)
                | Shelf::Opened
                | Shelf::Offered
        ) && let Some(items) = reply["items"].as_array_mut()
        {
            items.retain(|row| !self.is_hidden(row));
        }
        if matches!(shelf, Shelf::History | Shelf::Resume | Shelf::Recent) {
            reply["home"] = self.home(viewing);
        }
        Ok(reply)
    }

    /// Replace nothing that a film page already offered. Going back from a
    /// similar film must still find the one that led there.
    pub(super) fn relate(
        &mut self,
        id: &str,
        found: Vec<(Value, Option<MovieIdentity>)>,
        viewing: &Viewing,
    ) -> Result<Value, Failure> {
        let opened = (self.row(id)?.clone(), self.source(id));
        let row = &opened.0;
        let own = row["movieKey"].as_str().map(str::to_owned);
        let mut seen = HashSet::new();
        let mut identities = HashMap::new();
        let mut items = Vec::new();
        for (row, identity) in found {
            let key = row["movieKey"].as_str().or(row["id"].as_str());
            let Some(key) = key.map(str::to_owned) else {
                continue;
            };
            if row["id"] == id
                || Some(&key) == own.as_ref()
                || self.is_hidden(&row)
                || !seen.insert(key)
            {
                continue;
            }
            if let (Some(identity), Some(id)) = (identity, row["id"].as_str()) {
                identities.insert(id.to_owned(), identity);
            }
            items.push(row);
        }
        let mut rows = items.clone();
        rows.extend(self.rows(Shelf::Related).iter().take(240).cloned());
        self.update_with_identities(Shelf::Related, json!({"items":rows}), identities, viewing)?;
        // The server did not list this one here.
        self.keep_copies(Shelf::Opened, vec![opened], 241, viewing)?;
        Ok(json!({"items":items}))
    }

    /// Put `fresh` in front of the copies on `shelf`, and let the oldest go beyond `limit`.
    pub(super) fn keep_copies(
        &mut self,
        shelf: Shelf,
        fresh: Vec<(Value, Source)>,
        limit: usize,
        viewing: &Viewing,
    ) -> Result<(), Failure> {
        let ids = |rows: &[Value]| -> HashSet<String> {
            let ids = rows.iter().filter_map(|row| row["id"].as_str());
            ids.map(str::to_owned).collect()
        };
        let mut rows: Vec<_> = fresh.iter().map(|(row, _)| row.clone()).collect();
        let known = ids(&rows);
        let old = self.rows(shelf).iter();
        let old = old.filter(|row| row["id"].as_str().is_some_and(|id| !known.contains(id)));
        rows.extend(old.cloned());
        rows.truncate(limit);
        self.update(shelf, json!({"items":rows}), viewing)?;
        for (row, source) in fresh {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            match self.copies.get_mut(id) {
                Some(copy) => {
                    copy.folder_only &= source.folder_only;
                    copy.folders.extend(source.folders);
                    copy.unsure = source.unsure;
                }
                None => {
                    self.copies.insert(id.to_owned(), source);
                }
            }
        }
        let mut kept = ids(self.rows(Shelf::Opened));
        kept.extend(ids(self.rows(Shelf::Offered)));
        self.copies.retain(|id, _| kept.contains(id));
        Ok(())
    }

    /// Where the copy of `id` comes from, when there is one.
    pub(super) fn copy(&self, id: &str) -> Option<&Source> {
        self.copies.get(id)
    }

    /// The titles that these folders have listed, as far as it is known here.
    pub(super) fn titles_in(&self, closed: &HashSet<(uuid::Uuid, uuid::Uuid)>) -> HashSet<String> {
        let pages = self.pages.iter().filter(
            |(shelf, _)| matches!(shelf, Shelf::Children(r, p, _) | Shelf::Found(r, p) if closed.contains(&(*r, *p))),
        );
        let rows = pages.flat_map(|(_, page)| &page.rows);
        let listed = rows.filter_map(|row| row["id"].as_str());
        let copies = self.copies.iter().filter(|(_, copy)| copy.touches(closed));
        let copies = copies.map(|(id, _)| id.as_str());
        listed.chain(copies).map(str::to_owned).collect()
    }

    pub(super) fn resolve_folder_movie_key(
        &self,
        root: uuid::Uuid,
        parent: uuid::Uuid,
        offset: u32,
        page_keys: &[(String, MovieIdentity)],
        identity: &MovieIdentity,
    ) -> String {
        let mut matched: Option<String> = None;
        let mut inspect = |key: &str, existing: &MovieIdentity| -> bool {
            if !existing.compatible(identity) {
                return true;
            }
            match matched.as_deref() {
                None => {
                    matched = Some(key.to_owned());
                    true
                }
                Some(prev) if prev == key => true,
                Some(_) => {
                    matched = None;
                    false
                }
            }
        };
        if offset > 0 {
            for (_, page) in self
                .pages
                .range(Shelf::Children(root, parent, 0)..=Shelf::Children(root, parent, u32::MAX))
            {
                for row in &page.rows {
                    let Some(id) = row["id"].as_str() else {
                        continue;
                    };
                    let Some(key) = row["movieKey"].as_str() else {
                        continue;
                    };
                    let Some(existing) = page.identities.get(id) else {
                        continue;
                    };
                    if !inspect(key, existing) {
                        return identity.key();
                    }
                }
            }
        }
        for (key, existing) in page_keys {
            if !inspect(key, existing) {
                return identity.key();
            }
        }
        matched.unwrap_or_else(|| identity.key())
    }

    fn shelf_identities(&self, predicate: impl Fn(Shelf) -> bool) -> HashMap<&str, &MovieIdentity> {
        let mut map = HashMap::new();
        for (&shelf, page) in &self.pages {
            if predicate(shelf) {
                for (id, identity) in &page.identities {
                    map.entry(id.as_str()).or_insert(identity);
                }
            }
        }
        map
    }

    /// A shelf as it was read.
    pub(super) fn as_read(&self, shelf: Shelf) -> (Value, HashMap<String, MovieIdentity>) {
        let identities = self.pages.get(&shelf).map(|page| page.identities.clone());
        (
            json!({"items":self.rows(shelf)}),
            identities.unwrap_or_default(),
        )
    }

    /// What came to each library, without what a folder hides by now.
    pub(super) fn fresh(&self) -> Value {
        let rows = self.rows(Shelf::Fresh).iter();
        rows.filter(|row| !self.is_hidden(row)).cloned().collect()
    }

    fn rows(&self, shelf: Shelf) -> &[Value] {
        if self.doubted.contains(&shelf) {
            return &[];
        }
        self.pages.get(&shelf).map_or(&[], |page| &page.rows)
    }

    /// History has already reconciled this profile's marks with DatePlayed.
    /// Keep Resume as a fallback for servers that omit dates. Resolve each
    /// ID before filtering so a completion supersedes a stale resume point.
    ///
    /// The server keeps one mark for all editions of a title. Such a title is
    /// listed too, but only a place kept here carries its `edition`. History
    /// has blanked the server's mark for it, so Resume speaks for the server.
    pub(super) fn home(&self, viewing: &Viewing) -> Value {
        let hides = viewing.home_dismissals().unwrap_or_default();
        let hidden = |row: &Value| dismissed(&hides, row);
        let mut candidates: Vec<_> = self
            .rows(Shelf::History)
            .iter()
            .filter(|row| {
                row["nextEpisode"] != true
                    && (row["multiple"] != true || kept_here(row) || row["played"] == true)
            })
            .chain(self.rows(Shelf::Resume))
            .filter(|row| !self.is_hidden(row))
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
        let added = |shelf: Shelf| -> Vec<_> {
            self.rows(shelf)
                .iter()
                .filter(|row| !shown.contains(&row["id"]) && !self.is_hidden(row))
                .take(super::PAGE_SIZE)
                .filter_map(|row| {
                    let badge = latest
                        .get(&row["id"])
                        .copied()
                        .filter(|item| item["kind"] == row["kind"]);
                    let mut title = with_badge(row, badge).into_owned();
                    if hidden(&title) {
                        return None;
                    }
                    strip_routes(&mut title);
                    Some(Cow::Owned(title))
                })
                .collect()
        };
        let recent = added(Shelf::Recent);
        let films = self.pages.contains_key(&Shelf::NewFilms).then(|| {
            // Another copy of a film that is continued is that film.
            let identities =
                self.shelf_identities(|s| matches!(s, Shelf::Resume | Shelf::NewFilms));
            let rows = continuing.iter().cloned().map(Cow::Owned);
            let rows = grouped_cards(rows.chain(added(Shelf::NewFilms)), None, &identities);
            let rows = rows.into_iter().filter(|row| !shown.contains(&row["id"]));
            rows.map(Cow::into_owned).collect::<Vec<_>>()
        });
        // Continue is already newest first. Keep its chosen ID even when
        // Recently Added contains another copy with its own resume point.
        let identities = self.shelf_identities(|s| matches!(s, Shelf::Resume | Shelf::Recent));
        let rows = continuing.into_iter().map(Cow::Owned).chain(recent);
        let (continuing, recent): (Vec<_>, Vec<_>) = grouped_cards(rows, None, &identities)
            .into_iter()
            .partition(|row| shown.contains(&row["id"]));
        let mut home = json!({"continuing":continuing,"recent":recent});
        if let Some(films) = films {
            home["films"] = films.into();
        }
        // The episode after one that was finished. A show that has a place to go on from has no other.
        let next: Vec<_> = self
            .rows(Shelf::History)
            .iter()
            .filter(|row| row["nextEpisode"] == true && !hidden(row) && !self.is_hidden(row))
            .map(|row| {
                let mut row = row.clone();
                strip_routes(&mut row);
                row
            })
            .collect();
        if !next.is_empty() {
            home["next"] = next.into();
        }
        home
    }

    /// Retain the raw search/lookup page so clearing local marks restores exactly
    /// what the server provided. Never turn an offer into a viewing.
    fn grouped_shelf_items(&self, shelf: Shelf) -> Option<Value> {
        let page = self.pages.get(&shelf)?;
        if self.doubted.contains(&shelf) {
            return Some(Value::Array(Vec::new()));
        }
        let history = self.pages.get(&Shelf::History);
        let identities: HashMap<&str, &MovieIdentity> = page
            .identities
            .iter()
            .map(|(id, identity)| (id.as_str(), identity))
            .collect();
        let rows = page.rows.iter().filter(|row| !self.is_hidden(row));
        let rows = rows.map(|row| {
            let badge = history.and_then(|page| {
                page.rows.iter().find(|item| {
                    item["id"] == row["id"]
                        && item["kind"] == row["kind"]
                        && item["multiple"] != true
                        && item["nextEpisode"] != true
                })
            });
            Cow::Owned(with_badge(row, badge).into_owned())
        });
        let grouped = grouped_cards(rows, Some(&Options::default()), &identities)
            .into_iter()
            .map(Cow::into_owned)
            .collect();
        Some(Value::Array(grouped))
    }

    fn search_items(&self) -> Option<Value> {
        self.grouped_shelf_items(Shelf::Search)
    }

    fn lookup_items(&self) -> Option<Value> {
        self.grouped_shelf_items(Shelf::Lookup)
    }

    pub(super) fn refresh_search(&self, reply: &mut Value) {
        if let Some(items) = self.search_items() {
            reply["searchItems"] = items;
        }
    }

    /// The row of a title that may be opened. What a hidden folder has is not opened from a shelf or
    /// a search. A folder that is open, and a page that was opened before, still open it.
    pub(super) fn row(&self, id: &str) -> Result<&Value, Failure> {
        if !self.folders.hides(id) {
            return self.listed(id, |_| true);
        }
        self.listed(id, |shelf| {
            matches!(
                shelf,
                Shelf::Children(..) | Shelf::Found(..) | Shelf::Opened
            )
        })
    }

    /// The same for a phone, which has the title in a list of its own. The server is asked about it
    /// before it opens, so a shelf that is in doubt will do.
    pub(super) fn row_to_ask(&self, id: &str) -> Result<&Value, Failure> {
        self.row(id).or_else(|error| {
            let mut rows = self
                .doubted
                .iter()
                .filter_map(|shelf| self.pages.get(shelf));
            let row = rows.find_map(|page| page.rows.iter().find(|row| row["id"] == id));
            row.filter(|_| !self.folders.hides(id)).ok_or(error)
        })
    }

    /// The row of a title on a shelf that is `wanted`, hidden or not.
    fn listed(&self, id: &str, wanted: impl Fn(Shelf) -> bool) -> Result<&Value, Failure> {
        // Play the same point Home displays when another client advanced
        // the server's item after the last history query.
        if wanted(Shelf::Resume)
            && let Some(resume) = self.rows(Shelf::Resume).iter().find(|row| row["id"] == id)
            && let Some(history) = self.rows(Shelf::History).iter().find(|row| row["id"] == id)
            && (history["nextEpisode"] == true
                || resume["lastPlayed"].as_u64() > history["lastPlayed"].as_u64())
        {
            return Ok(resume);
        }
        self.pages
            .iter()
            .filter(|(key, _)| !matches!(key, Shelf::Music(..) | Shelf::Tracks(..)))
            .filter(|(key, _)| wanted(**key) && !self.doubted.contains(key))
            .flat_map(|(_, page)| &page.rows)
            // Folders and photos only grant access to the displayed image.
            .find(|row| row["id"] == id && row["folder"] != true && row["kind"] != "Photo")
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn allows_artwork(&self, id: &str) -> bool {
        if self.artwork_row(id).is_some_and(|row| {
            row["posterHidden"] == true
                || row["coverGeneration"]
                    .as_u64()
                    .is_some_and(|n| n != self.folders.set())
        }) {
            return false;
        }
        self.title(id).is_ok()
            || self.series_poster(id).is_some()
            || self.pages.iter().any(|(shelf, page)| {
                (matches!(shelf, Shelf::Children(..))
                    || matches!(shelf, Shelf::Fresh) && !self.folders.hides(id)
                    || matches!(shelf, Shelf::Offered) && !self.folders.hides(id)
                    || matches!(shelf, Shelf::Music(r, p, ..) if r == p))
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
        let first = Shelf::Music(root, album, Reader::Viewer, 0);
        let pages = self
            .pages
            .range(first..=Shelf::Music(root, album, Reader::Viewer, u32::MAX));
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

    /// The cover of a show is granted only while one of its episodes is listed.
    pub(super) fn series_poster(&self, id: &str) -> Option<&Value> {
        self.pages
            .values()
            .filter_map(|page| {
                let rows = page.rows.iter().filter(|row| !self.is_hidden(row));
                let mut posters = rows.map(|row| &row["seriesPoster"]);
                Some((page.generation, posters.find(|poster| poster["id"] == id)?))
            })
            .max_by_key(|(generation, _)| *generation)
            .map(|(_, poster)| poster)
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

    /// Where the row `id` comes from, for a refusal that is answered later: its pages may have made
    /// room for others by then.
    pub(super) fn source(&self, id: &str) -> Source {
        let folders = self.pages.iter().filter_map(|(shelf, page)| match *shelf {
            Shelf::Children(root, parent, _) | Shelf::Found(root, parent)
                if page.rows.iter().any(|row| row["id"] == id) =>
            {
                Some((root, parent))
            }
            _ => None,
        });
        let copy = self.copies.get(id);
        let before = copy.into_iter().flat_map(|source| &source.folders);
        Source {
            folder_only: self.folder_only(id) && copy.is_none_or(|source| source.folder_only),
            folders: folders.chain(before.copied()).collect(),
            unsure: false,
        }
    }

    fn folder_only(&self, id: &str) -> bool {
        !self.pages.iter().any(|(shelf, page)| {
            !matches!(
                shelf,
                Shelf::Children(..)
                    | Shelf::Found(..)
                    | Shelf::Music(..)
                    | Shelf::Tracks(..)
                    | Shelf::Opened
                    | Shelf::Offered
            ) && page.rows.iter().any(|row| row["id"] == id)
        })
    }

    /// The account may not open these folders, each under its library, any more. `titles` are what
    /// they have listed for anybody: see [`Self::titles_in`].
    pub(super) fn forget_folders(
        &mut self,
        closed: &HashSet<(uuid::Uuid, uuid::Uuid)>,
        titles: &HashSet<String>,
    ) {
        self.pages.retain(|shelf, _| match *shelf {
            Shelf::Children(root, parent, _)
            | Shelf::Music(root, parent, _, _)
            | Shelf::Tracks(root, parent, _) => !closed.contains(&(root, parent)),
            // It names no folder of what it found: any closed one of the library may have it.
            Shelf::Found(root, _) => !closed.iter().any(|(library, _)| *library == root),
            _ => true,
        });
        // A copy goes with the last folder that listed the title, unless something else lists it
        // now. The other copies do not count for that.
        let shelves = [Shelf::Opened, Shelf::Offered];
        let pages = shelves.map(|shelf| (shelf, self.pages.remove(&shelf)));
        let mut copies = std::mem::take(&mut self.copies);
        copies.retain(|id, source| {
            if titles.contains(id) && !source.survives(closed, self, id) {
                return false;
            }
            // A list of a whole library names no folder in it, and a search not even the library.
            source.unsure |= source.folder_only
                && source.folders.iter().all(|(root, folder)| {
                    root == folder && closed.iter().any(|(library, _)| library == root)
                });
            true
        });
        for (shelf, page) in pages {
            if let Some(mut page) = page {
                let kept =
                    |row: &Value| row["id"].as_str().is_some_and(|id| copies.contains_key(id));
                page.rows.retain(kept);
                self.pages.insert(shelf, page);
            }
        }
        self.copies = copies;
    }

    /// History proved the title is gone. Its earlier Recent or Resume row must
    /// not put it back in the same reply through Home.
    pub(super) fn withdraw_title(&mut self, id: &str) {
        self.copies.remove(id);
        for (shelf, page) in &mut self.pages {
            if matches!(shelf, Shelf::Children(..)) {
                continue;
            }
            page.rows.retain(|row| row["id"] != id);
            page.identities.remove(id);
        }
    }

    /// This row is not in the folder any more, or is given anew.
    pub(super) fn remove_child(&mut self, (root, parent): (uuid::Uuid, uuid::Uuid), id: &str) {
        for (shelf, page) in &mut self.pages {
            if matches!(shelf, Shelf::Children(r, p, _) | Shelf::Tracks(r, p, _) if (*r, *p) == (root, parent))
            {
                page.rows.retain(|row| row["id"] != id);
                page.identities.remove(id);
            }
        }
    }

    /// All films were read, and the list is another one now: these, in this order. The new ones
    /// among them are `fresh`, from what was `read` again.
    pub(super) fn reorder_movies(
        &mut self,
        order: &[uuid::Uuid],
        read: &[uuid::Uuid],
        fresh: Vec<Value>,
        fresh_identities: HashMap<String, MovieIdentity>,
    ) -> Result<(), Failure> {
        let (mut rows, mut identities) = (HashMap::new(), HashMap::new());
        for (_, page) in self
            .pages
            .iter()
            .filter(|(shelf, _)| matches!(shelf, Shelf::Movies(_)))
        {
            identities.extend(page.identities.clone());
            let known = page.rows.iter();
            rows.extend(
                known.filter_map(|row| Some((row["id"].as_str()?.to_owned(), row.clone()))),
            );
        }
        // What was read again and is not among the fresh ones is not to be shown any more.
        for id in read.iter().map(|id| id.simple().to_string()) {
            rows.remove(&id);
            identities.remove(&id);
        }
        identities.extend(fresh_identities);
        rows.extend(
            fresh
                .into_iter()
                .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row))),
        );
        let rows: Vec<_> = order
            .iter()
            .filter_map(|id| rows.remove(&id.simple().to_string()))
            .take(MAX_MOVIES)
            .collect();
        let bytes = serde_json::to_vec(&rows)
            .map_err(|_| Failure::InvalidReply)?
            .len();
        let others = self.pages.iter();
        let others = others.filter(|(shelf, _)| !matches!(shelf, Shelf::Movies(_)));
        if bytes + others.map(|(_, page)| page.bytes).sum::<usize>() > MAX_METADATA_BYTES {
            return Err(Failure::InvalidReply);
        }
        let kept: HashSet<_> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
        identities.retain(|id, _| kept.contains(id.as_str()));
        self.pages
            .retain(|shelf, _| !matches!(shelf, Shelf::Movies(_)));
        self.generation += 1;
        self.pages.insert(
            Shelf::Movies(0),
            Page {
                generation: self.generation,
                rows,
                identities,
                bytes,
                complete: true,
            },
        );
        Ok(())
    }

    /// The server does not list this title any more.
    pub(super) fn forget_copy(&mut self, id: &str) {
        self.copies.remove(id);
        for shelf in [Shelf::Opened, Shelf::Offered] {
            if let Some(page) = self.pages.get_mut(&shelf) {
                page.rows.retain(|row| row["id"] != id);
            }
        }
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
        let identities = self.shelf_identities(|s| matches!(s, Shelf::Movies(_)));
        let rows = self
            .pages
            .iter()
            .filter(|(key, _)| matches!(key, Shelf::Movies(_)) && !self.doubted.contains(key))
            .flat_map(|(_, page)| &page.rows)
            .filter(|&row| !self.is_hidden(row) && seen.insert(&row["id"]))
            .map(|row| with_badge(row, badges.get(&row["id"]).copied()));
        grouped_cards(rows, Some(options), &identities)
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

/// Whether this History row shows a place kept on this computer.
fn kept_here(row: &Value) -> bool {
    row["device"].is_string()
}

/// Keep the original catalogue metadata and authorization. A fresher history
/// observation changes only the displayed badge and eligibility for filters.
/// A title with several editions takes only a mark that was made here.
fn with_badge<'a>(row: &'a Value, history: Option<&Value>) -> Cow<'a, Value> {
    let Some(history) = history else {
        return Cow::Borrowed(row);
    };
    let runtime = |item: &Value| item["duration"].as_f64().unwrap_or_default();
    let editions = row["multiple"] == true || history["multiple"] == true;
    let comparable = if editions {
        row["multiple"] == history["multiple"] && kept_here(history)
    } else {
        (runtime(history) - runtime(row)).abs() <= 2.0
    };
    if !comparable || history["lastPlayed"].as_u64() < row["lastPlayed"].as_u64() {
        return Cow::Borrowed(row);
    }
    let mut projected = row.clone();
    for key in ["played", "position", "progress", "lastPlayed"] {
        projected[key] = history[key].clone();
    }
    if let Some(edition) = history.get("edition") {
        // The place is measured in the edition it belongs to.
        projected["edition"] = edition.clone();
        projected["duration"] = history["duration"].clone();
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
