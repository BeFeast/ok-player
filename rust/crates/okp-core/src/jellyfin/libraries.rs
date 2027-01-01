//! User views are ordered, account-scoped navigation grants. A shell can ask
//! for one page under an issued folder, never for an arbitrary server item.
use super::news::{FolderNews, Lists, News};
use super::{Catalogue, Failure, PAGE_SIZE, Server, Shelf, Visibility, discover, field, viewing};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

const FIELDS: &str =
    "Overview,Genres,MediaSourceCount,RecursiveItemCount,Tags,CustomRating,ParentId,ProviderIds";

/// These rows of a folder, as its pages list them.
fn by_ids(
    server: &Server,
    parent: Uuid,
    sort: Option<Sort>,
    ids: &[Uuid],
) -> Result<Value, Failure> {
    let ids: Vec<_> = ids.iter().map(|id| id.simple().to_string()).collect();
    let (ids, parent) = (ids.join(","), parent.simple().to_string());
    let limit = PAGE_SIZE.to_string();
    let mut query = vec![
        ("parentId", parent.as_str()),
        ("ids", ids.as_str()),
        ("collapseBoxSetItems", "false"),
        ("limit", limit.as_str()),
        ("enableTotalRecordCount", "true"),
        ("enableUserData", "true"),
        ("fields", FIELDS),
    ];
    if let Some((by, order)) = sort.map(Sort::query) {
        query.extend([("sortBy", by), ("sortOrder", order)]);
    }
    server.get("/Items", &query)
}

/// The rows of a folder in their order, and how many there are, without anything about them.
pub(super) fn order(
    server: &Server,
    parent: Uuid,
    sort: Option<Sort>,
    start: usize,
    count: usize,
) -> Result<(Vec<Uuid>, usize), Failure> {
    let parent = parent.simple().to_string();
    let mut query = vec![
        ("parentId", parent.as_str()),
        ("recursive", "false"),
        ("collapseBoxSetItems", "false"),
    ];
    if let Some((by, order)) = sort.map(Sort::query) {
        query.extend([("sortBy", by), ("sortOrder", order)]);
    }
    super::order(server, &query, start, count)
}

/// Read these new rows of a folder, and all that [`Libraries::children`] wants to know of them.
/// Nothing when a set among them has to be looked into first.
pub(super) fn warm(
    server: &Server,
    visibility: &Visibility,
    (_, parent): (Uuid, Uuid),
    sort: Option<Sort>,
    ids: &[Uuid],
) -> Result<Option<super::server::Tape>, Failure> {
    let (read, tape) = super::server::record(|| {
        for ids in ids.chunks(PAGE_SIZE) {
            let page = by_ids(server, parent, sort, ids)?;
            let (rows, ..) = page_rows(&page, 0)?;
            // A library among the rows of the virtual Folders view has a grant of its own. Looking for
            // what it is in would close it: see `in_scope` in `children`.
            let asks_more = |row: &Value| {
                matches!(
                    row["Type"].as_str(),
                    Some("BoxSet" | "CollectionFolder" | "UserView")
                )
            };
            if !visibility.shows_all() && rows.iter().any(asks_more) {
                return Ok(false);
            }
            visibility.prepare_rows(server, rows)?;
            if !visibility.restricted() && !visibility.shows_all() {
                visibility.prepare_found(server, rows)?;
            }
            folder_counts(server, visibility, &parent.simple().to_string(), rows)?;
        }
        Ok(true)
    });
    Ok(read?.then_some(tape))
}

/// Contents read to count what a folder holds. A larger tree gets no numbers.
const MAX_COUNTED: usize = 1000;
const MAX_DEPTH: usize = 32;
const MAX_FOLDERS: usize = 65_536;
/// Shows one search offers from one library.
const MAX_SERIES: usize = 20;

#[derive(Clone, Copy)]
struct Folder {
    virtual_parent: bool,
    mixed_sources: bool,
    music: bool,
    /// Seasons, series, playlists and albums have an intrinsic item order.
    ordered: bool,
    /// Where each reader goes on.
    next: [Option<Cursor>; READERS],
    /// How far the songs of an album were read without a gap. They are one list for both readers.
    songs: u32,
    /// A search in it would find everything: see [`gathered_folder`].
    gathered: bool,
}

const READERS: usize = 3;
type Cursor = (u32, bool, Option<Sort>);

/// Who reads a folder. Each keeps a place of its own, so a page that lists all albums, a phone and a
/// viewer who opens the same library do not stop each other.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reader {
    #[default]
    Viewer,
    Albums,
    /// A paired phone. The window cannot ask in its name.
    #[serde(skip)]
    Phone,
}

/// A library order is applied by the server before pagination, so every
/// page continues one global order and no page is re-sorted by the client.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Sort {
    AlbumArtistYear,
    AlbumArtistNewest,
    AlbumArtistTitle,
    Title,
    Year,
    DateAdded,
}

impl Sort {
    fn album_only(self) -> bool {
        matches!(
            self,
            Sort::AlbumArtistYear | Sort::AlbumArtistNewest | Sort::AlbumArtistTitle
        )
    }

    fn query(self) -> (&'static str, &'static str) {
        match self {
            Sort::AlbumArtistYear => (
                "AlbumArtist,ProductionYear,SortName",
                "Ascending,Ascending,Ascending",
            ),
            Sort::AlbumArtistNewest => (
                "AlbumArtist,ProductionYear,SortName",
                "Ascending,Descending,Ascending",
            ),
            Sort::AlbumArtistTitle => ("AlbumArtist,SortName", "Ascending,Ascending"),
            Sort::Title => ("SortName", "Ascending"),
            Sort::Year => ("ProductionYear,SortName", "Descending,Ascending"),
            Sort::DateAdded => ("DateCreated,SortName", "Descending,Ascending"),
        }
    }
}

/// One way to list a folder: what a search found in it, or who reads it and whether it is read as
/// music. A library of music lists albums then, and otherwise what its directory holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Listing {
    Search,
    Read(Reader, bool),
}

/// The folders in one listing. A listing that begins anew says nothing of what its later pages hold,
/// so what was there before stays until the new one has come to its end.
#[derive(Default)]
struct Listed {
    before: HashSet<Uuid>,
    now: HashSet<Uuid>,
    /// How far `now` goes without a gap.
    end: u32,
}

impl Listed {
    /// The rows from `offset` to `end` hold these folders, and `last` when no row follows.
    fn read(&mut self, offset: u32, end: u32, last: bool, folders: impl Iterator<Item = Uuid>) {
        if offset == 0 {
            self.before.extend(self.now.drain());
            self.end = 0;
        }
        self.now.extend(folders);
        if offset > self.end {
            return; // a phone can read out of turn
        }
        self.end = self.end.max(end);
        if last {
            self.before.clear();
        }
    }

    fn folders(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.before.iter().chain(&self.now).copied()
    }

    fn remove(&mut self, folder: Uuid) {
        self.before.remove(&folder);
        self.now.remove(&folder);
    }
}

struct PendingSets {
    sort: Option<Sort>,
    bytes: usize,
    // Projected metadata only. No listing or artwork grant until a member is proved.
    nodes: Vec<(Uuid, Value)>,
}

#[derive(Default)]
pub(super) struct Libraries {
    pending: HashMap<(Uuid, Uuid, u32), PendingSets>,
    folders: HashMap<(Uuid, Uuid), Folder>,
    /// The folders that each folder lists, all under the library that comes first.
    inside: HashMap<(Uuid, Uuid), HashMap<Listing, Listed>>,
    /// The libraries that the server has refused, and not opened again since.
    shut: HashSet<Uuid>,
    /// What refusals have closed for the window and for phones since [`Libraries::take_refused`].
    refused: HashSet<(Uuid, Uuid)>,
    /// What the shell has read, for as long as it wants to hear what changes there.
    pub(super) lists: Lists,
    pub(super) news: News,
    /// How many pages came through [`Libraries::news`].
    patches: u32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    root: Uuid,
    parent: Uuid,
    #[serde(default)]
    offset: u32,
    #[serde(default)]
    retry: bool,
    #[serde(default)]
    music: bool,
    #[serde(default)]
    sort: Option<Sort>,
    /// `albums` only with `music`.
    #[serde(default)]
    reader: Reader,
    /// Only these rows, for a list that was read. It goes on as before.
    #[serde(skip)]
    only: Option<Vec<Uuid>>,
}

impl Page {
    pub(super) fn key(&self) -> (Uuid, Uuid) {
        (self.root, self.parent)
    }

    pub(super) fn begins(&self) -> bool {
        !self.retry && self.offset == 0
    }
}

pub(super) fn refusal() -> Value {
    json!({"accessDenied":true,"error":Failure::Denied.message()})
}

/// The visible roots as entries, in server order.
pub(super) fn root_entries(visibility: &Visibility) -> Vec<Value> {
    let mut seen = HashSet::new();
    visibility
        .roots()
        .iter()
        .filter(|row| id(row).is_some_and(|root| seen.insert(root)))
        .filter_map(|row| entry(row, true))
        .collect()
}

fn id(row: &Value) -> Option<Uuid> {
    Uuid::parse_str(row["Id"].as_str()?)
        .ok()
        .filter(|v| !v.is_nil())
}

fn virtual_folder(row: &Value) -> bool {
    row["LocationType"] == "Virtual"
        || matches!(
            row["Type"].as_str(),
            Some("UserView" | "Playlist" | "BoxSet" | "MusicArtist" | "Genre" | "MusicGenre")
        )
        || matches!(
            row["CollectionType"].as_str(),
            Some("boxsets" | "playlists" | "folders")
        )
}

/// The server puts the contents of such a folder together without its database, and leaves the text
/// of a search out: it answers with everything inside. A box set and a playlist are like that before
/// version 12, a season in every version (its `GetItemsInternal`), and of the views all but the
/// grouped films and shows.
fn gathered_folder(row: &Value) -> bool {
    match row["Type"].as_str() {
        Some("BoxSet" | "Playlist" | "Season") => true,
        Some("CollectionFolder") => matches!(
            row["CollectionType"].as_str(),
            Some("boxsets" | "playlists")
        ),
        Some("UserView") => !matches!(row["CollectionType"].as_str(), Some("movies" | "tvshows")),
        _ => false,
    }
}

/// Whether a phone can play what is in a library of this collection type. One without a type is
/// mixed. A type that is not known here is left out, and so are the views `folders` and `playlists`,
/// which gather from all the others.
pub(super) fn holds_videos(collection: Option<&str>) -> bool {
    const WITH: [&str; 8] = [
        "movies",
        "tvshows",
        "homevideos",
        "musicvideos",
        "trailers",
        "boxsets",
        "mixed",
        "unknown",
    ];
    collection.is_none_or(|kind| WITH.iter().any(|it| kind.eq_ignore_ascii_case(it)))
}

fn ordered_folder(row: &Value) -> bool {
    matches!(
        row["Type"].as_str(),
        Some("Series" | "Season" | "Playlist" | "MusicAlbum")
    )
}

fn folder(row: &Value) -> bool {
    row["IsFolder"] == true
        || matches!(
            row["Type"].as_str(),
            Some(
                "Folder"
                    | "Series"
                    | "Season"
                    | "MusicAlbum"
                    | "MusicArtist"
                    | "Playlist"
                    | "BoxSet"
                    | "CollectionFolder"
                    | "UserView"
                    | "PhotoAlbum"
                    | "Genre"
                    | "MusicGenre"
            )
        )
}

pub(super) fn track_order(track: &Value) -> (u64, u64) {
    // Keep Jellyfin's tie order, including distinct songs numbered 0/0.
    (
        track["disc"].as_u64().unwrap_or(1),
        track["number"].as_u64().unwrap_or(0),
    )
}

fn entry(row: &Value, is_folder: bool) -> Option<Value> {
    let mut node = json!({
        "id":id(row)?.simple().to_string(), "title":field(row,"Name").ok()?,
        "kind":row["Type"].as_str().unwrap_or("Folder"), "folder":is_folder,
        "collection":row["CollectionType"].as_str(),
    });
    if matches!(
        row["Type"].as_str(),
        Some("Audio" | "MusicAlbum" | "AudioBook")
    ) {
        let mut artists = row["Artists"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(16)
            .collect::<Vec<_>>();
        if artists.is_empty() || row["Type"] == "MusicAlbum" {
            let names = row["AlbumArtists"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|artist| artist["Name"].as_str())
                .take(16)
                .collect::<Vec<_>>();
            if !names.is_empty() {
                artists = names;
            } else if let Ok(artist) = field(row, "AlbumArtist") {
                artists = vec![artist];
            }
        }
        node["artists"] = json!(artists);
        node["year"] = row["ProductionYear"]
            .as_u64()
            .filter(|y| (1..=9999).contains(y))
            .into();
        node["disc"] = row["ParentIndexNumber"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .into();
        node["number"] = row["IndexNumber"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .into();
        node["duration"] = row["RunTimeTicks"]
            .as_u64()
            .map(|n| n as f64 / 10_000_000.0)
            .into();
        let genres = row["Genres"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(8)
            .collect::<Vec<_>>();
        if !genres.is_empty() {
            node["genres"] = json!(genres);
        }
        if let Some(overview) = row["Overview"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let capped: String = overview.chars().take(2000).collect();
            node["overview"] = json!(capped);
        }
    }
    Some(node)
}

fn page_rows(page: &Value, offset: u32) -> Result<(&[Value], u32, Option<u32>), Failure> {
    let rows = page["Items"]
        .as_array()
        .filter(|rows| rows.len() <= PAGE_SIZE)
        .ok_or(Failure::InvalidReply)?;
    let end = offset
        .checked_add(rows.len() as u32)
        .ok_or(Failure::InvalidReply)?;
    let total = page["TotalRecordCount"]
        .as_u64()
        .filter(|n| *n <= i32::MAX as u64 && *n >= u64::from(end))
        .ok_or(Failure::InvalidReply)?;
    if page
        .get("StartIndex")
        .is_some_and(|v| v.as_u64() != Some(u64::from(offset)))
        || (rows.is_empty() && u64::from(end) < total)
    {
        return Err(Failure::InvalidReply);
    }
    let next = (u64::from(end) < total).then_some(end);
    Ok((rows, end, next))
}

enum SetCheck {
    Empty,
    Visible(Option<Value>),
}

impl SetCheck {
    fn member_cover(policy: &Visibility, row: &Value, id: Uuid, generation: u64) -> Option<Value> {
        if !policy.permits_poster(row) {
            return None;
        }
        let mut cover = json!({});
        super::posters::project_artwork(row, &mut cover);
        let tag = cover["artworkTag"].as_str()?;
        cover["artworkTag"] =
            crate::sha256sums::sha256_hex(format!("{id}:{tag}").as_bytes()).into();
        cover["coverSource"] = id.simple().to_string().into();
        cover["coverGeneration"] = generation.into();
        Some(cover)
    }

    fn cover(&self, node: &mut Value) {
        if node["artwork"] != true
            && let Self::Visible(Some(cover)) = self
        {
            for key in [
                "artwork",
                "artworkTag",
                "artworkKind",
                "coverSource",
                "coverGeneration",
            ] {
                if let Some(value) = cover.get(key) {
                    node[key] = value.clone();
                }
            }
        }
    }
}

/// Verify visibility and, if needed, keep looking for a member with artwork.
/// Reusing its image issues no separate catalogue or playback grant.
fn visible_set(
    server: &Server,
    visibility: &Visibility,
    set: Uuid,
    seen: &mut HashSet<Uuid>,
    depth: usize,
    stopped: &AtomicBool,
    needs_cover: bool,
) -> Result<SetCheck, Failure> {
    if depth >= MAX_DEPTH || seen.len() >= MAX_COUNTED || !seen.insert(set) {
        return Err(Failure::InvalidReply);
    }
    if stopped.load(Ordering::Acquire) {
        return Err(Failure::Unavailable);
    }
    if visibility.folders().waiting() {
        let ancestry = server.ancestors(set)?;
        if !visibility.permits_collection_ancestry(set, &ancestry) {
            return Ok(SetCheck::Empty);
        }
    }
    let parent = set.simple().to_string();
    let mut offset = 0;
    let mut unchecked = false;
    let mut visible = false;
    let mut playlist = false;
    let result = (|| loop {
        if stopped.load(Ordering::Acquire) {
            return Err(Failure::Unavailable);
        }
        let page = server.collection_members(&[
            ("parentId", &parent),
            ("recursive", "false"),
            ("collapseBoxSetItems", "false"),
            ("startIndex", &offset.to_string()),
            ("limit", &PAGE_SIZE.to_string()),
            ("enableTotalRecordCount", "true"),
            ("enableUserData", "false"),
            ("enableImages", if needs_cover { "true" } else { "false" }),
            ("enableImageTypes", "Primary,Thumb,Backdrop"),
            ("imageTypeLimit", "1"),
            ("fields", "Genres,Tags,CustomRating,ParentId"),
        ])?;
        let (members, _, next) = page_rows(&page, offset)?;
        for member in members {
            let generation = visibility.folders().set();
            let Some(child) = id(member) else { continue };
            if child == set && member["Type"] == "BoxSet" {
                return Err(Failure::InvalidReply);
            }
            if child == set
                || !visibility.permits_child(member)
                || field(member, "Name").is_err()
                || (visibility.folders().hides_some() && visibility.folders().hides_row(member))
            {
                continue;
            }
            if member["Type"] == "Playlist" {
                // A playlist has no physical ancestry to authorize borrowed artwork.
                playlist = true;
                continue;
            }
            if member["Type"] == "BoxSet" {
                match visible_set(
                    server,
                    visibility,
                    child,
                    seen,
                    depth + 1,
                    stopped,
                    needs_cover,
                ) {
                    Ok(proof @ SetCheck::Visible(Some(_))) => return Ok(proof),
                    Ok(SetCheck::Visible(None)) if !needs_cover => {
                        return Ok(SetCheck::Visible(None));
                    }
                    Ok(SetCheck::Visible(None)) => visible = true,
                    Ok(SetCheck::Empty) => {}
                    Err(Failure::FoldersLoading | Failure::AncestryRefused) => unchecked = true,
                    Err(error) => return Err(error),
                }
                continue;
            }
            if !(folder(member)
                || super::item(member).is_some()
                || matches!(
                    member["Type"].as_str(),
                    Some("Audio" | "AudioBook" | "Photo")
                ))
            {
                continue;
            }
            let cover = needs_cover
                .then(|| SetCheck::member_cover(visibility, member, child, generation))
                .flatten();
            if visible && cover.is_none() {
                continue;
            }
            if visibility.shows_all()
                || !visibility.restricted() && generation > 0 && !visibility.folders().hides_some()
            {
                visibility.folders().place(member);
            } else {
                if stopped.load(Ordering::Acquire) {
                    return Err(Failure::Unavailable);
                }
                visibility.prepare_found(server, std::slice::from_ref(member))?;
                match visibility.release_found(member) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(Failure::FoldersLoading | Failure::AncestryRefused) => {
                        unchecked = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            if !needs_cover || cover.is_some() {
                return Ok(SetCheck::Visible(cover));
            }
            visible = true;
        }
        let Some(start) = next else {
            return if visible || playlist {
                Ok(SetCheck::Visible(None))
            } else if unchecked {
                Err(Failure::AncestryRefused)
            } else {
                Ok(SetCheck::Empty)
            };
        };
        offset = start;
    })();
    // An optional cover lookup cannot retract an already established visibility proof.
    match result {
        Err(Failure::Expired | Failure::AccountClosed) => result,
        Err(_) if visible => Ok(SetCheck::Visible(None)),
        _ => result,
    }
}

/// Missing answers stay distinct from negative ones. A broken resource affects
/// just that set. An outage stops the page while keeping completed proofs.
fn check_sets(
    server: &Server,
    visibility: &Visibility,
    sets: &[(Uuid, bool)],
) -> Result<HashMap<Uuid, SetCheck>, Failure> {
    let ids: Vec<_> = sets.iter().map(|&(id, _)| id).collect();
    let covers: HashSet<_> = sets
        .iter()
        .filter_map(|&(id, wanted)| wanted.then_some(id))
        .collect();
    let answers = std::sync::Mutex::new(HashMap::new());
    let checked = super::in_turn(server.patience, || {
        Visibility::probe_parallel(
            &ids,
            || true,
            |set, stopped| {
                match visible_set(
                    server,
                    visibility,
                    set,
                    &mut HashSet::new(),
                    0,
                    stopped,
                    covers.contains(&set),
                ) {
                    Ok(show) => {
                        answers
                            .lock()
                            .map_err(|_| Failure::Unavailable)?
                            .insert(set, show);
                    }
                    Err(
                        error @ (Failure::Expired
                        | Failure::AccountClosed
                        | Failure::Unavailable
                        | Failure::RateLimited),
                    ) => return Err(error),
                    Err(_) => {}
                }
                Ok(())
            },
        )
    });
    if let Err(error @ (Failure::Expired | Failure::AccountClosed)) = checked {
        return Err(error);
    }
    answers.into_inner().map_err(|_| Failure::Unavailable)
}

fn describe_missing(reply: &mut Value, count: usize) {
    if count > 0 {
        reply["missingCount"] = count.into();
        reply["missing"] = super::remote::collections_missing(count).into();
    }
}

/// How many titles each folder of a listing holds. The server's own number includes titles the
/// content policy hides, so with a policy in force the contents are read and counted here. A
/// folder that is not in the answer has no number to show.
fn folder_counts(
    server: &Server,
    visibility: &Visibility,
    parent: &str,
    rows: &[Value],
) -> Result<HashMap<Uuid, u64>, Failure> {
    let told: HashMap<Uuid, u64> = rows
        .iter()
        .filter(|row| row["Type"] == "Folder")
        .filter_map(|row| Some((id(row)?, row["RecursiveItemCount"].as_u64()?)))
        .collect();
    if visibility.restricted() {
        return Ok(HashMap::new());
    }
    if visibility.shows_all() || told.values().all(|count| *count == 0) {
        return Ok(told);
    }
    let limit = MAX_COUNTED.to_string();
    let reply = match server.get(
        "/Items",
        &[
            ("parentId", parent),
            ("recursive", "true"),
            ("collapseBoxSetItems", "false"),
            ("limit", limit.as_str()),
            ("enableTotalRecordCount", "true"),
            ("enableUserData", "false"),
            ("enableImages", "false"),
            ("fields", "Genres,Tags,CustomRating,ParentId"),
        ],
    ) {
        Ok(reply) => reply,
        Err(Failure::Expired) => return Err(Failure::Expired),
        // The number is an extra. The listing itself is good.
        Err(_) => return Ok(HashMap::new()),
    };
    let Some(inside) = reply["Items"].as_array().filter(|inside| {
        reply["TotalRecordCount"]
            .as_u64()
            .is_some_and(|total| total <= inside.len() as u64)
    }) else {
        return Ok(HashMap::new());
    };
    let known: HashMap<Uuid, &Value> = inside
        .iter()
        .filter_map(|row| Some((id(row)?, row)))
        .collect();
    let mut counts = HashMap::new();
    for title in inside.iter().filter(|row| !folder(row)) {
        let mut row = title;
        let mut top = None;
        for _ in 0..MAX_DEPTH {
            if !visibility.eligible(row) {
                break;
            }
            let above = row["ParentId"]
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok());
            // Stop at the listed folder: the storage directory of the library is in the
            // reply as well, above it.
            top = above.filter(|key| told.contains_key(key));
            if top.is_some() {
                break;
            }
            let Some(next) = above.and_then(|key| known.get(&key)) else {
                break;
            };
            row = next;
        }
        if let Some(top) = top {
            *counts.entry(top).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

impl Libraries {
    /// Empty. With `live` it remembers what is read, to tell what becomes of it.
    pub(super) fn telling(news: &News, live: bool) -> Self {
        Self {
            lists: match live {
                true => Lists::live(),
                false => Lists::default(),
            },
            news: news.clone(),
            ..Self::default()
        }
    }

    pub(super) fn load(&mut self, visibility: &Visibility) -> Value {
        self.folders.clear();
        self.inside.clear();
        self.pending.clear();
        let mut roots = Vec::new();
        for row in visibility.roots() {
            let (Some(root), Some(node)) = (id(row), entry(row, true)) else {
                continue;
            };
            let key = (root, root);
            if self.folders.contains_key(&key) {
                continue;
            }
            self.folders.insert(
                key,
                Folder {
                    virtual_parent: !visibility.physical_root(row),
                    gathered: gathered_folder(row),
                    mixed_sources: matches!(row["Type"].as_str(), Some("BoxSet" | "Playlist")),
                    music: row["CollectionType"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("music")),
                    ordered: false,
                    next: [None; READERS],
                    songs: 0,
                },
            );
            roots.push(node);
        }
        Value::Array(roots)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.folders.is_empty()
    }

    /// The server refuses this folder. It is closed in every library that lists it, and so is what
    /// can be reached only through it. A library stays on the list: the content policy issued it,
    /// and the server is asked again when it is opened. The caller closes the rest: see
    /// [`super::Jellyfin::close_refused`].
    pub(super) fn refuse(&mut self, parent: Uuid, policy: &Visibility) {
        policy.forget_root(parent);
        for page in self.pending.values_mut() {
            page.nodes.retain(|(id, _)| *id != parent);
        }
        if self.folders.contains_key(&(parent, parent)) {
            self.shut.insert(parent);
        }
        let keys = self.folders.keys().filter(|(_, folder)| *folder == parent);
        let roots: Vec<_> = keys.map(|(root, _)| *root).collect();
        for root in roots {
            let closed = self.close(root, parent);
            self.refused.extend(closed);
        }
    }

    /// Whether `folder` lists the folder `child`, both under their library.
    pub(super) fn lists(&self, folder: (Uuid, Uuid), child: (Uuid, Uuid)) -> bool {
        let listings = self.inside.get(&folder).into_iter().flatten();
        child.0 == folder.0
            && listings
                .flat_map(|(_, listed)| listed.folders())
                .any(|listed| listed == child.1)
    }

    /// Ask for a library that was refused before. What is to be continued in it the server tells
    /// also when it is closed.
    pub(super) fn try_shut(&mut self, server: &Server, root: Uuid) -> Result<(), Failure> {
        if self.shut.contains(&root) {
            let parent = root.simple().to_string();
            let one = [("parentId", parent.as_str()), ("limit", "1")];
            server.get("/Items", &one)?;
            self.shut.remove(&root);
        }
        Ok(())
    }

    /// Whether some library lists `folder` and the server has not refused it.
    pub(super) fn is_open_somewhere(&self, folder: Uuid) -> bool {
        self.folders.keys().any(|(_, open)| *open == folder)
    }

    /// Whether the server looks for a text inside this open folder.
    pub(super) fn is_searched(&self, folder: &(Uuid, Uuid)) -> bool {
        self.folders.get(folder).is_some_and(|open| !open.gathered)
    }

    pub(super) fn is_open(&self, folder: &(Uuid, Uuid)) -> bool {
        self.folders.contains_key(folder)
    }

    fn reachable(&self, root: Uuid, start: Uuid) -> HashSet<Uuid> {
        let mut open = HashSet::from([start]);
        let mut next = vec![start];
        while let Some(folder) = next.pop() {
            let listings = self.inside.get(&(root, folder)).into_iter().flatten();
            for child in listings.flat_map(|(_, listed)| listed.folders()) {
                if open.insert(child) {
                    next.push(child);
                }
            }
        }
        open
    }

    fn close(&mut self, root: Uuid, parent: Uuid) -> HashSet<(Uuid, Uuid)> {
        // A reread can omit an open folder. Only a refusal of its whole library
        // can revoke that grant when there is no longer a path to it.
        let branch = (parent != root).then(|| self.reachable(root, parent));
        self.inside.remove(&(root, parent));
        if root != parent {
            // Listed again by one of them, it is open through that one only.
            let folders = self.inside.iter_mut().filter(|(key, _)| key.0 == root);
            let listings = folders.flat_map(|(_, listings)| listings.values_mut());
            listings.for_each(|listed| listed.remove(parent));
        }
        let open = self.reachable(root, root);
        let mut closed = HashSet::from([(root, parent)]);
        self.folders.retain(|&(library, folder), _| {
            let stays = library != root
                || open.contains(&folder)
                || branch.as_ref().is_some_and(|ids| !ids.contains(&folder));
            if !stays {
                closed.insert((library, folder));
            }
            stays
        });
        self.inside.retain(|key, _| !closed.contains(key));
        self.pending
            .retain(|&(library, folder, _), _| !closed.contains(&(library, folder)));
        if let Some(library) = self.folders.get_mut(&(root, parent)) {
            library.next = [None; READERS];
        }
        closed
    }

    /// What a refusal has closed, each folder under its library.
    pub(super) fn take_refused(&mut self) -> HashSet<(Uuid, Uuid)> {
        std::mem::take(&mut self.refused)
    }

    /// The closed folders that no other library lists.
    pub(super) fn gone(&self, closed: &HashSet<(Uuid, Uuid)>) -> HashSet<Uuid> {
        let mut gone: HashSet<_> = closed.iter().map(|(_, folder)| *folder).collect();
        for key in self.folders.keys().filter(|key| !closed.contains(*key)) {
            gone.remove(&key.1);
        }
        gone
    }

    /// A page request for a phone, which repeats a page after a lost reply and
    /// can share a folder with another phone. It always uses one order per
    /// folder, so any offset continues the same list. Only an issued folder
    /// gets one.
    pub(super) fn continue_at(&mut self, root: Uuid, parent: Uuid, offset: u32) -> Option<Page> {
        let folder = self.folders.get_mut(&(root, parent))?;
        let sort = (!folder.ordered).then_some(Sort::Title);
        folder.next[Reader::Phone as usize] = Some((offset, false, sort));
        Some(Page {
            root,
            parent,
            offset,
            retry: false,
            music: false,
            sort,
            reader: Reader::Phone,
            only: None,
        })
    }

    /// Shows of one issued library whose name matches, each with a grant to
    /// open it. Under a policy only a show proven to be in that library counts.
    pub(super) fn find_series(
        &mut self,
        server: &Server,
        visibility: &Visibility,
        root: Uuid,
        name: &str,
    ) -> Result<Vec<Value>, Failure> {
        let scope = *self
            .folders
            .get(&(root, root))
            .ok_or(Failure::InvalidRequest)?;
        let parent = root.simple().to_string();
        let limit = MAX_SERIES.to_string();
        let reply = server.get(
            "/Items",
            &[
                ("parentId", parent.as_str()),
                ("recursive", "true"),
                ("includeItemTypes", "Series"),
                ("searchTerm", name),
                ("limit", limit.as_str()),
                ("enableUserData", "false"),
                ("fields", "Tags,CustomRating,ParentId"),
            ],
        )?;
        self.shut.remove(&root);
        visibility.retry_absent();
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let rows = &rows[..rows.len().min(MAX_SERIES)];
        if visibility.folders().needs_proof() {
            visibility.prove_short(server, rows)?;
        } else {
            visibility.prepare(server, rows)?;
        }
        let mut found = Vec::new();
        for row in rows {
            let (Some(series), Some(mut node)) = (id(row), entry(row, true)) else {
                continue;
            };
            if row["Type"] != "Series"
                || self.folders.contains_key(&(series, series))
                || !visibility.permits(row)
                || visibility.folders().hides_row(row)
                || (visibility.restricted() && visibility.proven_root(series) != Some(root))
            {
                continue;
            }
            if self.folders.len() >= MAX_FOLDERS {
                return Err(Failure::InvalidReply);
            }
            super::posters::project_artwork(row, &mut node);
            self.folders.entry((root, series)).or_insert(Folder {
                virtual_parent: scope.virtual_parent || virtual_folder(row),
                gathered: gathered_folder(row),
                mixed_sources: matches!(row["Type"].as_str(), Some("BoxSet" | "Playlist")),
                music: false,
                ordered: true,
                next: [None; READERS],
                songs: 0,
            });
            let listings = self.inside.entry((root, root)).or_default();
            let search = listings.entry(Listing::Search).or_default();
            search.now.insert(series);
            found.push(node);
        }
        Ok(found)
    }

    fn retry_sets(
        &mut self,
        server: &Server,
        visibility: &Visibility,
        catalogue: &mut Catalogue,
        key: (Uuid, Uuid, u32),
        sort: Option<Sort>,
    ) -> Result<Value, Failure> {
        let (root, parent, _) = key;
        let page = self
            .pending
            .get(&key)
            .filter(|page| page.sort == sort)
            .ok_or(Failure::InvalidRequest)?;
        let candidates: Vec<_> = page
            .nodes
            .iter()
            .filter(|(id, _)| visibility.not_denied(*id))
            .map(|(id, node)| (*id, node["artwork"] != true))
            .collect();
        let checked = check_sets(server, visibility, &candidates)?;
        let mut entries = Vec::new();
        let mut grants = Vec::new();
        let mut remaining = Vec::new();
        for (id, node) in &page.nodes {
            if !visibility.not_denied(*id) {
                continue;
            }
            match checked.get(id) {
                Some(proof @ SetCheck::Visible(_)) => {
                    grants.push(*id);
                    let mut node = node.clone();
                    proof.cover(&mut node);
                    visibility.folders().prove(*id);
                    entries.push(node);
                }
                Some(SetCheck::Empty) => {}
                None => remaining.push((*id, node.clone())),
            }
        }
        if self.folders.len() + grants.len() > MAX_FOLDERS {
            return Err(Failure::InvalidReply);
        }
        catalogue.add_set_covers(key, &entries)?;
        let ordered = self.folders[&(root, parent)].ordered;
        let listed = self
            .inside
            .entry((root, parent))
            .or_default()
            .entry(Listing::Read(Reader::Viewer, false))
            .or_default();
        for child in grants {
            listed.now.insert(child);
            self.folders.entry((root, child)).or_insert(Folder {
                virtual_parent: true,
                mixed_sources: true,
                music: false,
                ordered,
                gathered: true,
                next: [None; READERS],
                songs: 0,
            });
        }
        let next =
            self.folders[&(root, parent)].next[Reader::Viewer as usize].map(|cursor| cursor.0);
        let mut reply = json!({"entries":entries,"nextOffset":next});
        describe_missing(&mut reply, remaining.len());
        self.lists.read_sets((root, parent), &reply);
        if remaining.is_empty() {
            self.pending.remove(&key);
        } else if let Some(page) = self.pending.get_mut(&key) {
            // Retain the original byte reservation until the page is complete.
            page.nodes = remaining;
        }
        Ok(reply)
    }

    pub(super) fn children(
        &mut self,
        server: &Server,
        visibility: &Visibility,
        viewing: &viewing::Viewing,
        catalogue: &mut Catalogue,
        Page {
            root,
            parent,
            offset,
            retry,
            music,
            sort,
            reader,
            only,
        }: Page,
    ) -> Result<Value, Failure> {
        let key = (root, parent);
        let scope = *self.folders.get(&key).ok_or(Failure::InvalidRequest)?;
        let albums = music && root == parent;
        let songs = music && root != parent;
        // Album tracks keep Disc -> Track order whatever the grid shows.
        // A mode for another collection is a stale or confused request.
        let sort = if albums {
            Some(sort.unwrap_or(Sort::AlbumArtistYear))
        } else if songs || scope.ordered {
            None
        } else if sort.is_some_and(Sort::album_only) {
            return Err(Failure::InvalidRequest);
        } else {
            sort
        };
        if retry {
            if reader != Reader::Viewer || music || !visibility.not_denied(parent) {
                return Err(Failure::InvalidRequest);
            }
            return self.retry_sets(server, visibility, catalogue, (root, parent, offset), sort);
        }
        // A page continues only the cursor issued for the same order. A reply
        // for an order the shell has since replaced cannot extend its list.
        if !visibility.not_denied(parent)
            || (offset != 0 && only.is_none() && Some((offset, music, sort)) != scope.next[reader as usize])
            || (music && !scope.music)
            || (reader == Reader::Albums && !music)
            // The other reader has begun the list anew, and is not here yet.
            || (songs && offset > scope.songs)
        {
            return Err(Failure::InvalidRequest);
        }
        let parent_id = parent.simple().to_string();
        let start = offset.to_string();
        let limit = PAGE_SIZE.to_string();
        let mut query = vec![
            ("parentId", parent_id.as_str()),
            ("recursive", if music { "true" } else { "false" }),
            ("collapseBoxSetItems", "false"),
            ("startIndex", start.as_str()),
            ("limit", limit.as_str()),
            ("enableTotalRecordCount", "true"),
            (
                "enableUserData",
                if viewing.private || music {
                    "false"
                } else {
                    "true"
                },
            ),
            (
                "fields",
                if music {
                    "Overview,Genres,Tags,CustomRating,ParentId"
                } else {
                    FIELDS
                },
            ),
        ];
        let kind = if albums { "MusicAlbum" } else { "Audio" };
        if music {
            query.push(("includeItemTypes", kind));
        }
        if songs {
            query.extend([
                ("sortBy", "ParentIndexNumber,IndexNumber,SortName"),
                ("sortOrder", "Ascending"),
            ]);
        } else if let Some((by, order)) = sort.map(Sort::query) {
            query.extend([("sortBy", by), ("sortOrder", order)]);
        }
        let page = match &only {
            Some(ids) => by_ids(server, parent, sort, ids),
            None => server.get("/Items", &query),
        };
        let page = match page {
            Err(Failure::Denied) => {
                // Retire the grants even if a later request reaches the core before the shell has
                // removed the now-inaccessible rows. The other folders were not refused.
                self.refuse(parent, visibility);
                return Ok(refusal());
            }
            other => other?,
        };
        if root == parent {
            self.shut.remove(&root);
            visibility.retry_absent();
        }
        let (rows, end, next) = match only {
            Some(_) => (page_rows(&page, 0)?.0, offset, None),
            None => page_rows(&page, offset)?,
        };
        // A CollectionFolder exposes the children of one or more storage
        // directories. Their display ParentId can be the physical directory,
        // not the user view. A different known library is never such an alias.
        let display_parent = |row: &Value| {
            row["ParentId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|id| !id.is_nil())
        };
        let in_scope = |row: &Value| {
            // The virtual Folders view can repeat entire /UserViews roots.
            // They have their own grants, not ancestry under this directory.
            // Probing a root as a child would cache a denial against its ID.
            if id(row).is_some_and(|item| self.folders.contains_key(&(item, item))) {
                return false;
            }
            if music
                && (row["Type"] != kind
                    || display_parent(row)
                        .is_some_and(|p| p != root && self.folders.contains_key(&(p, p))))
            {
                return false;
            }
            if songs {
                if folder(row) {
                    return false;
                }
                // A multi-disc release can have storage folders between the
                // album and its tracks. A conflicting AlbumId is never valid.
                if !row["AlbumId"].is_null() {
                    return row["AlbumId"]
                        .as_str()
                        .and_then(|s| Uuid::parse_str(s).ok())
                        == Some(parent);
                }
            }
            scope.virtual_parent
                || row["ParentId"].is_null()
                || display_parent(row).is_some_and(|p| {
                    p == parent
                        || (parent == root
                            && !self.folders.contains_key(&(p, p))
                            && visibility.not_denied(p))
                })
        };
        let folders = visibility.folders();
        let virtual_list =
            |row: &Value| matches!(row["Type"].as_str(), Some("BoxSet" | "Playlist"));
        let mut unchecked = HashSet::new();
        if !music && folders.waiting() {
            let start = std::time::Instant::now();
            folders.wait_in_flight(server, std::time::Duration::from_secs(2));
            if folders.waiting() {
                let pending = rows.iter().filter(|row| {
                    in_scope(row)
                        && visibility.permits_child(row)
                        && !virtual_list(row)
                        && id(row).is_some_and(|child| child != parent && child != root)
                });
                let left = std::time::Duration::from_secs(5).saturating_sub(start.elapsed());
                match super::in_turn(left, || visibility.verify_children(server, pending)) {
                    Ok(missing) => unchecked = missing,
                    Err(Failure::Unavailable | Failure::RateLimited) if folders.waiting() => {
                        return Err(Failure::FoldersUnavailable);
                    }
                    Err(Failure::Unavailable | Failure::RateLimited) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let hidden = |row: &Value| {
            !((music || virtual_list(row)) && folders.waiting()) && folders.hides_row(row)
        };
        // Folder metadata never tells whether the members themselves carry adult labels.
        let check_members = !visibility.shows_all();
        let mut requested = HashSet::new();
        let pending: Vec<_> = rows
            .iter()
            .filter(|row| {
                row["Type"] == "BoxSet"
                    && !hidden(row)
                    && in_scope(row)
                    && visibility.permits_child(row)
            })
            .filter_map(|row| {
                let child = id(row)?;
                if child == parent || child == root || !requested.insert(child) {
                    return None;
                }
                let mut node = json!({});
                super::posters::project_artwork(row, &mut node);
                let needs_cover = node["artwork"] != true;
                (check_members || needs_cover).then_some((child, needs_cover))
            })
            .collect();
        let sets = check_sets(server, visibility, &pending)?;
        let mut missing = Vec::new();
        let needs_proof = |row: &Value| {
            visibility.restricted()
                && !virtual_list(row)
                && (scope.virtual_parent
                    || row["LocationType"] == "Virtual"
                    || display_parent(row) != Some(parent))
        };
        // A virtual album inside a physical Music library can span different
        // storage folders, but does not turn its library into an aggregate.
        let aggregate =
            scope.virtual_parent && (!music || self.folders[&(root, root)].virtual_parent);
        visibility.prepare_rows(
            server,
            rows.iter().filter(|row| {
                in_scope(row)
                    && needs_proof(row)
                    && !id(row).is_some_and(|child| unchecked.contains(&child))
                    && id(row).is_some_and(|child| child != parent && child != root)
            }),
        )?;
        let counts = folder_counts(server, visibility, &parent_id, rows)?;
        // Only a film library is sure to hold nothing but videos.
        let videos_only = visibility
            .roots()
            .iter()
            .any(|row| id(row) == Some(root) && row["CollectionType"] == "movies");
        // A collection gathers titles from everywhere. While adult content is off, one of them can lie
        // in a folder that browsing hides, and its row does not say so.
        let gathers = (reader == Reader::Phone || scope.mixed_sources)
            && scope.virtual_parent
            && !visibility.restricted()
            && !visibility.shows_all();
        if gathers && !folders.waiting() {
            visibility.prepare_found(server, rows)?;
        }
        let mut entries = Vec::new();
        let mut catalogue_rows = Vec::new();
        let mut page_identities = HashMap::new();
        let mut page_movie_keys = Vec::new();
        let mut tracks = Vec::new();
        let mut grants = Vec::new();
        let mut seen = HashSet::new();
        for (index, row) in rows.iter().enumerate() {
            let Some(child) = id(row) else { continue };
            if child == parent
                || child == root
                || !visibility.permits_child(row)
                || hidden(row)
                || unchecked.contains(&child)
                || (gathers && !virtual_list(row) && !visibility.permits_found(row))
                || !in_scope(row)
                || (needs_proof(row)
                    && !visibility
                        .proven_root(child)
                        .is_some_and(|matched| matched == root || aggregate))
                || !seen.insert(child)
                || (check_members
                    && row["Type"] == "BoxSet"
                    && matches!(sets.get(&child), Some(SetCheck::Empty)))
            {
                continue;
            }
            let is_folder = folder(row);
            let Some(mut node) = entry(row, is_folder) else {
                continue;
            };
            if !music && reader == Reader::Viewer && only.is_none() {
                node["folderIndex"] = (offset + index as u32).into();
            }
            if is_folder {
                super::posters::project_artwork(row, &mut node);
                if check_members && row["Type"] == "BoxSet" && !sets.contains_key(&child) {
                    missing.push((child, node));
                    continue;
                }
                if row["Type"] == "BoxSet"
                    && let Some(proof) = sets.get(&child)
                {
                    proof.cover(&mut node);
                    folders.prove(child);
                }
                if let Some(&count) = counts.get(&child) {
                    node["itemCount"] = count.into();
                    node["videosOnly"] = videos_only.into();
                }
                if !music && node["artwork"] == true {
                    catalogue_rows.push(node.clone());
                }
                grants.push((
                    (root, child),
                    Folder {
                        virtual_parent: scope.virtual_parent || virtual_folder(row),
                        gathered: gathered_folder(row),
                        mixed_sources: matches!(row["Type"].as_str(), Some("BoxSet" | "Playlist")),
                        music: albums,
                        ordered: scope.ordered || ordered_folder(row),
                        next: [None; READERS],
                        songs: 0,
                    },
                ));
            } else if !music && node["kind"] == "Photo" {
                super::posters::project_artwork(row, &mut node);
                if node["artwork"] == true {
                    catalogue_rows.push(node.clone());
                }
            } else if !music && matches!(node["kind"].as_str(), Some("Audio" | "AudioBook")) {
                // A playlist or folder lists songs outside a Music library.
                // They can start the audio handoff, never a video command.
                tracks.push(node.clone());
            } else if let Some((mut video, identity)) =
                discover::project_with_identity(row, true, visibility)
            {
                if let Some(identity) = identity {
                    let resolved_key = catalogue.resolve_folder_movie_key(
                        root,
                        parent,
                        offset,
                        &page_movie_keys,
                        &identity,
                    );
                    video["movieKey"] = resolved_key.clone().into();
                    page_movie_keys.push((resolved_key, identity.clone()));
                    if let Some(video_id) = video["id"].as_str() {
                        page_identities.insert(video_id.to_owned(), identity);
                    }
                }
                let mut reply = json!({"items":[video]});
                viewing.redact(&mut reply);
                node["video"] = reply["items"][0].take();
                catalogue_rows.push(node["video"].clone());
                if !scope.virtual_parent {
                    visibility.remember_child(row, root);
                }
            }
            entries.push(node);
        }
        if only.is_some() && !missing.is_empty() {
            return Err(Failure::Unavailable);
        }
        let pending_bytes = if reader == Reader::Viewer && !music && !missing.is_empty() {
            let bytes = serde_json::to_vec(&missing)
                .map_err(|_| Failure::InvalidReply)?
                .len();
            let retained: usize = self
                .pending
                .iter()
                .filter(|((r, p, _), _)| offset != 0 || (*r, *p) != key)
                .map(|(_, page)| page.bytes)
                .sum();
            if bytes + retained > discover::MAX_METADATA_BYTES {
                return Err(Failure::InvalidReply);
            }
            bytes
        } else {
            0
        };
        if self.folders.len() + grants.len() > MAX_FOLDERS {
            return Err(Failure::InvalidReply);
        }
        if songs {
            entries.sort_by_key(track_order);
        }
        if music {
            // The songs of an album are one list, whoever reads them.
            let reader = if albums { reader } else { Reader::Viewer };
            catalogue.update(
                Shelf::Music(root, parent, reader, offset),
                json!({"items":entries, "nextOffset":next}),
                viewing,
            )?;
        } else {
            catalogue.update_with_identities(
                Shelf::Children(root, parent, offset),
                json!({"items":catalogue_rows}),
                page_identities,
                viewing,
            )?;
            catalogue.update(
                Shelf::Tracks(root, parent, offset),
                json!({"items":tracks, "nextOffset":next}),
                viewing,
            )?;
        }
        if !songs {
            let listings = self.inside.entry(key).or_default();
            let listed = listings.entry(Listing::Read(reader, music)).or_default();
            let inside = grants.iter().map(|((_, child), _)| *child);
            if only.is_some() {
                listed.now.extend(inside);
            } else {
                listed.read(offset, end, next.is_none(), inside);
            }
        }
        for (key, grant) in grants {
            self.folders
                .entry(key)
                .and_modify(|old| {
                    old.music |= grant.music;
                    old.virtual_parent |= grant.virtual_parent;
                    old.ordered |= grant.ordered;
                })
                .or_insert(grant);
        }
        if only.is_some() {
            return Ok(json!({"entries":entries}));
        }
        let mut places = scope.next;
        places[reader as usize] = next.map(|n| (n, music, sort));
        let read = if !songs {
            scope.songs
        } else if offset == 0 {
            end
        } else {
            end.max(scope.songs)
        };
        self.folders.insert(
            key,
            Folder {
                next: places,
                songs: read,
                ..scope
            },
        );
        let mut reply =
            json!({"entries":entries, "nextOffset":next, "sortable":!(songs || scope.ordered)});
        describe_missing(&mut reply, missing.len());
        if !unchecked.is_empty() {
            reply["missing"] =
                "Some items could not be checked. Reload this folder to try again.".into();
            reply["reloadFolder"] = true.into();
        }
        if reader == Reader::Viewer && !music {
            if offset == 0 {
                self.pending.retain(|&(r, p, _), _| (r, p) != key);
            }
            if !missing.is_empty() {
                self.pending.insert(
                    (root, parent, offset),
                    PendingSets {
                        sort,
                        nodes: missing,
                        bytes: pending_bytes,
                    },
                );
            }
        }
        if scope.gathered && !music {
            reply["filterLocally"] = true.into();
        }
        if reader == Reader::Viewer {
            if music {
                self.lists.forget_folder(key);
            } else {
                let rows = rows.iter().filter_map(id);
                let number = self.news.number();
                self.lists
                    .read_folder(key, (offset, sort), rows, &mut reply, number);
            }
        }
        Ok(reply)
    }

    /// What is new in a folder whose rows a shell has as they were at `since`. Nothing when it has to
    /// be read again. The server is not asked.
    pub(super) fn news(
        &mut self,
        (server, visibility): (&Server, &Visibility),
        viewing: &viewing::Viewing,
        catalogue: &mut Catalogue,
        (root, parent): (Uuid, Uuid),
        (since, number): (u64, u64),
    ) -> Option<Value> {
        let key = (root, parent);
        let (patch, sort, rows, mut shown) = match self.lists.take_folder(key, since) {
            FolderNews::Nothing => {
                self.lists.gave_folder(key, number, None);
                return Some(Value::Null);
            }
            FolderNews::Again => return None,
            FolderNews::Patch {
                patch,
                sort,
                rows,
                shown,
            } => (patch, sort, rows, shown),
        };
        let here: HashSet<_> = patch.order.iter().copied().collect();
        let fresh: HashSet<_> = patch.fresh.iter().copied().collect();
        let left = rows
            .iter()
            .filter(|row| !here.contains(row) || fresh.contains(row));
        let mut removed = Vec::new();
        for row in left {
            let name = row.simple().to_string();
            catalogue.remove_child((root, parent), &name);
            if shown.remove(row) {
                removed.push(name);
            }
        }
        let entries = super::server::replay(patch.tape, || {
            let mut entries = HashMap::new();
            for ids in patch.fresh.chunks(PAGE_SIZE) {
                self.patches += 1;
                let page = Page {
                    root,
                    parent,
                    // Pages of their own, behind all that the server numbers.
                    offset: i32::MAX as u32 + self.patches,
                    retry: false,
                    music: false,
                    sort,
                    reader: Reader::Viewer,
                    only: Some(ids.to_vec()),
                };
                let reply = self.children(server, visibility, viewing, catalogue, page)?;
                for entry in reply["entries"].as_array().into_iter().flatten() {
                    if let Some(row) = entry["id"].as_str().and_then(|id| Uuid::parse_str(id).ok())
                    {
                        entries.insert(row, entry.clone());
                    }
                }
            }
            Ok::<_, Failure>(entries)
        });
        let Ok(mut entries) = entries else {
            self.lists.forget_folder(key);
            return None;
        };
        let (mut added, mut after) = (Vec::new(), None);
        for row in &patch.order {
            if let Some(entry) = entries.remove(row) {
                added.push(json!({"after":after, "entry":entry}));
                shown.insert(*row);
            }
            if shown.contains(row) {
                after = Some(row.simple().to_string());
            }
        }
        let next = (!patch.whole).then_some(patch.order.len() as u32);
        let before = self.folders.get(&key)?.next[Reader::Viewer as usize].map(|it| it.0);
        if let Some(folder) = self.folders.get_mut(&key) {
            folder.next[Reader::Viewer as usize] = next.map(|next| (next, false, sort));
        }
        self.lists
            .gave_folder(key, number, Some((patch.order, patch.whole, shown)));
        let nothing = removed.is_empty() && added.is_empty() && next == before;
        Some(match nothing {
            true => Value::Null,
            false => json!({"root":root.simple().to_string(), "parent":parent.simple().to_string(),
                "removed":removed, "added":added, "nextOffset":next}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jellyfin::tests::serve_with_hook;

    #[test]
    fn visible_collection_skips_adult_movie_artwork_when_posters_are_filtered() {
        let (url, calls) = serve_with_hook(vec![(200, br#"{"Items":[]}"#.to_vec(), "")], |_| {});
        let server = Server::new(&url).unwrap();
        let policy = Visibility::load(&server, false, Vec::new(), None, false).unwrap();
        calls.join().unwrap();

        let adult = Uuid::from_u128(1);
        let ordinary = Uuid::from_u128(2);
        let members = [
            (
                adult,
                json!({"Id":adult,"Type":"Movie","Tags":["Adult"],"ImageTags":{"Primary":"adult"}}),
            ),
            (
                ordinary,
                json!({"Id":ordinary,"Type":"Movie","ImageTags":{"Primary":"ordinary"}}),
            ),
        ];
        // These members have already been accepted for display. Exercise only the
        // poster policy so hiding adult titles cannot mask a cover regression.
        let collection = |members: &[(Uuid, Value)]| {
            let cover = members
                .iter()
                .find_map(|(id, row)| SetCheck::member_cover(&policy, row, *id, 0));
            let mut node = json!({"artwork":false});
            SetCheck::Visible(cover).cover(&mut node);
            (node["artwork"].clone(), node["coverSource"].clone())
        };
        assert_eq!(
            (collection(&members), collection(&members[..1])),
            (
                (json!(true), json!(ordinary.simple().to_string())),
                (json!(false), Value::Null),
            ),
        );
    }
}
