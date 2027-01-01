//! A saved playlist owns identities, never live stream addresses. Only an
//! explicit Play resolves visible IDs. Reopen the exact original on each
//! decoder request, even after a pause, seek to another row, or repeat.
use super::*;
use crate::jellyfin::viewing::{PlaceOf, Places};
use crate::jellyfin::{
    Jellyfin, Visibility, field, hidden_folders::HiddenFolders, in_turn, posters, turn_left,
};
use crate::playlist_library::{PlaylistEntry, PlaylistSource};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const PAGE: usize = 64;
const MAX_ENTRIES: usize = 10_000;
/// The longest queue made of a folder: the title that was chosen waits for the answer.
const MAX_FOLDER: usize = 500;
/// The label of a saved row without a title. Access to it may have been
/// withdrawn, so it says nothing about what the row was.
const UNTITLED: &str = "Jellyfin title";

#[derive(Clone)]
pub(super) struct Pin {
    item: Uuid,
    edition: String,
    title: String,
}

impl Pin {
    pub(super) fn new(item: Uuid, edition: &str, title: &str) -> Self {
        Self {
            item,
            edition: edition.to_owned(),
            title: title
                .chars()
                .filter(|c| !c.is_control())
                .take(300)
                .collect(),
        }
    }

    fn entry(&self, profile: &str) -> Result<PlaylistEntry, Failure> {
        let source = PlaylistSource::Jellyfin {
            profile: profile.to_owned(),
            item: self.item,
            edition: self
                .edition
                .strip_prefix(ALBUM_FILE)
                .unwrap_or(&self.edition)
                .to_owned(),
        };
        if !source.valid() {
            return Err(Failure::InvalidRequest);
        }
        let label = if self.title.trim().is_empty() {
            UNTITLED.to_owned()
        } else {
            self.title.clone()
        };
        Ok(PlaylistEntry { label, source })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::jellyfin) struct Album {
    root: Uuid,
    parent: Uuid,
    tracks: Vec<Uuid>,
}

#[derive(Default)]
struct CheckedRows {
    rows: HashMap<Uuid, Value>,
    unchecked: HashMap<Uuid, Value>,
    verified_sets: HashMap<Uuid, u64>,
    pending_folders: Option<Arc<HiddenFolders>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckMode {
    RowOnly,
    Cached,
    Fresh,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GroupKey {
    Folder(Uuid),
    Item(Uuid),
}

fn non_nil_uuid(row: &Value, key: &str) -> Option<Uuid> {
    row[key]
        .as_str()
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .filter(|id| !id.is_nil())
}

fn is_video_row(row: &Value) -> bool {
    matches!(
        row["Type"].as_str(),
        Some("Movie" | "Episode" | "Video" | "MusicVideo")
    )
}

fn group_key(policy: &Visibility, id: Uuid, row: &Value) -> GroupKey {
    if !policy.restricted()
        && let Some(parent) = non_nil_uuid(row, "ParentId")
    {
        GroupKey::Folder(parent)
    } else {
        GroupKey::Item(id)
    }
}

/// The IDs in a saved file are untrusted. Use the same authenticated batched
/// lookup and folder visibility policy as browsing and lookup. Never follow a server-provided URL.
pub(super) fn visible_rows(
    server: &Arc<Server>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Value>, Failure> {
    let checked = checked_rows(server, ids, Refused::Fails, CheckMode::Cached)?;
    if !checked.unchecked.is_empty() {
        return Err(Failure::FoldersUnavailable);
    }
    Ok(checked.rows)
}

fn visible_row_fresh(server: &Arc<Server>, item: Uuid) -> Result<Option<(Value, u64)>, Failure> {
    let mut checked = checked_rows(server, &[item], Refused::Fails, CheckMode::Fresh)?;
    if checked.unchecked.contains_key(&item) {
        return Err(Failure::FoldersUnavailable);
    }
    let verified_set = checked.verified_sets.remove(&item).unwrap_or(0);
    Ok(checked.rows.remove(&item).map(|row| (row, verified_set)))
}

/// What becomes of the question when the content filter refuses one of its titles.
#[derive(Clone, Copy, PartialEq)]
enum Refused {
    /// Nothing is answered. A playlist that names such a title may be a forged one.
    Fails,
    /// The title is left out, as one that is not listed. The others are answered.
    LeftOut,
}

const SAVED_FIELDS: &str = "MediaSources,Genres,Tags,CustomRating,ParentId,SeasonId,SeriesId";

fn checked_rows(
    server: &Arc<Server>,
    ids: &[Uuid],
    refused: Refused,
    mode: CheckMode,
) -> Result<CheckedRows, Failure> {
    let policy = server.visibility()?;
    policy.retry_absent();
    let folders = policy.folders();
    if mode != CheckMode::RowOnly
        && !policy.shows_all()
        && !policy.restricted()
        && (folders.set() > 0 || folders.waiting())
    {
        folders.start(server);
    }
    let mut seen = HashSet::new();
    let ids: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let mut seen_rows = HashSet::new();
    let mut candidates = Vec::new();
    for chunk in ids.chunks(PAGE) {
        let keys = chunk
            .iter()
            .map(|id| id.simple().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let reply = server.get(
            "/Items",
            &[
                ("ids", &keys),
                ("enableUserData", "false"),
                ("fields", SAVED_FIELDS),
                ("collapseBoxSetItems", "false"),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let rows = reply["Items"]
            .as_array()
            .filter(|rows| rows.len() <= PAGE)
            .ok_or(Failure::InvalidReply)?
            .clone();
        for mut row in rows {
            let id = Uuid::parse_str(field(&row, "Id")?).map_err(|_| Failure::InvalidReply)?;
            if !chunk.contains(&id) || row["IsFolder"] == true {
                return Err(Failure::Denied);
            }
            if !seen_rows.insert(id) {
                return Err(Failure::InvalidReply);
            }
            if !policy.eligible(&row) {
                // Explicit local content filters on the row itself still reject a forged playlist,
                // while a row whose ParentId is a closed/private library is hidden individually.
                if refused == Refused::Fails && policy.refuses_row_itself(&row) {
                    return Err(Failure::Denied);
                }
                continue;
            }
            folders.place(&row);
            if mode != CheckMode::Fresh
                && !policy.shows_all()
                && !folders.waiting()
                && (folders.hides_row(&row) || folders.hides(&id.simple().to_string()))
            {
                continue;
            }
            if !policy.permits_poster(&row) {
                row["ImageTags"] = Value::Null;
                row["BackdropImageTags"] = Value::Null;
            }
            candidates.push((id, row));
        }
    }
    if policy.shows_all() || mode == CheckMode::RowOnly {
        let set = folders.set();
        let mut checked = CheckedRows::default();
        for (id, row) in candidates {
            checked.verified_sets.insert(id, set);
            checked.rows.insert(id, row);
        }
        return Ok(checked);
    }
    if policy.restricted() && !policy.has_physical_roots() {
        return Ok(CheckedRows::default());
    }

    let limit = server.patience.min(Visibility::ANCESTOR_TURN);
    let resolve_in_turn = || -> Result<CheckedRows, Failure> {
        if mode == CheckMode::Fresh
            && !policy.restricted()
            && !folders.waiting()
            && candidates
                .iter()
                .any(|(id, row)| folders.hides_row(row) || folders.hides(&id.simple().to_string()))
        {
            let wait_budget = turn_left().unwrap_or(limit) / 2;
            folders.refresh_in_turn(server, wait_budget)?;
        } else if mode == CheckMode::Cached
            && !policy.restricted()
            && folders.set() == 0
            && policy.has_physical_roots()
            && candidates.len() > Visibility::ANCESTOR_PROBES
        {
            folders.start(server);
            let wait_budget = turn_left().unwrap_or(limit) / 2;
            folders.wait_in_flight(server, wait_budget);
        }

        let set = folders.set();
        let folders_ready = !policy.restricted() && !folders.waiting() && set > 0;
        let mut checked = CheckedRows::default();
        if !policy.restricted() && set == 0 && (folders.waiting() || folders.set() > 0) {
            checked.pending_folders = Some(Arc::clone(folders));
        }
        let mut group_order = Vec::new();
        let mut groups: HashMap<GroupKey, Vec<(Uuid, Value)>> = HashMap::new();
        for (id, row) in candidates {
            if !folders.waiting()
                && (folders.hides_row(&row) || folders.hides(&id.simple().to_string()))
            {
                continue;
            }
            if mode != CheckMode::Fresh {
                if folders_ready && is_video_row(&row) && non_nil_uuid(&row, "ParentId").is_some() {
                    checked.verified_sets.insert(id, set);
                    checked.rows.insert(id, row);
                    continue;
                }
                if let Some(open) = policy.cached_ancestry(id, &row, set) {
                    if open {
                        checked.verified_sets.insert(id, set);
                        checked.rows.insert(id, row);
                    }
                    continue;
                }
            }
            let key = group_key(&policy, id, &row);
            groups
                .entry(key)
                .or_insert_with(|| {
                    group_order.push(key);
                    Vec::new()
                })
                .push((id, row));
        }
        if group_order.is_empty() {
            return Ok(checked);
        }

        let active_len = group_order.len().min(Visibility::ANCESTOR_PROBES);
        for key in &group_order[active_len..] {
            if let Some(members) = groups.remove(key) {
                checked.unchecked.extend(members);
            }
        }
        let mut first_ids = Vec::with_capacity(active_len);
        let mut group_by_first = HashMap::with_capacity(active_len);
        for key in &group_order[..active_len] {
            if let Some(members) = groups.remove(key) {
                let first = members[0].0;
                first_ids.push(first);
                group_by_first.insert(first, (*key, members));
            }
        }

        let overwrite = mode == CheckMode::Fresh;
        let probes_left = AtomicUsize::new(Visibility::ANCESTOR_PROBES);
        let folder_verdicts: Mutex<HashMap<GroupKey, bool>> = Mutex::new(HashMap::new());
        let absent_items: Mutex<HashSet<Uuid>> = Mutex::new(HashSet::new());
        let check = |first: Uuid, stopped: &AtomicBool| -> Result<(), Failure> {
            let (key, members) = &group_by_first[&first];
            for (item, row) in members {
                if stopped.load(Ordering::Acquire) {
                    return Err(Failure::Unavailable);
                }
                if server.closed() || !Arc::ptr_eq(&policy, &server.visibility()?) {
                    return Err(Failure::InvalidRequest);
                }
                let claimed = probes_left
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                    .is_ok();
                if !claimed {
                    break;
                }
                match server.probe_ancestors(*item) {
                    Ok(reply) => match policy.record_ancestry(*item, row, set, &reply, overwrite) {
                        Ok(open) => {
                            folder_verdicts
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(*key, open);
                            break;
                        }
                        Err(Failure::InvalidReply) => continue,
                        Err(error) => return Err(error),
                    },
                    Err(Failure::NotListed) => {
                        policy.record_absent_item(*item);
                        absent_items
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(*item);
                        continue;
                    }
                    Err(
                        error @ (Failure::Expired
                        | Failure::AccountClosed
                        | Failure::InvalidRequest
                        | Failure::Unavailable
                        | Failure::RateLimited
                        | Failure::Redirect),
                    ) => return Err(error),
                    Err(_) => continue,
                }
            }
            Ok(())
        };
        let outcome = if first_ids.len() <= 4 {
            let stopped = AtomicBool::new(false);
            first_ids
                .iter()
                .try_for_each(|&first| check(first, &stopped))
        } else {
            Visibility::probe_parallel(&first_ids, || true, check)
        };
        if let Err(error @ (Failure::Expired | Failure::AccountClosed | Failure::InvalidRequest)) =
            outcome
        {
            return Err(error);
        }
        let folder_verdicts = folder_verdicts
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        let absent_items = absent_items
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);

        for first in first_ids {
            let Some((key, members)) = group_by_first.remove(&first) else {
                continue;
            };
            let verdict = folder_verdicts.get(&key).copied();
            for (id, row) in members {
                if !folders.waiting()
                    && (folders.hides_row(&row) || folders.hides(&id.simple().to_string()))
                {
                    continue;
                }
                if absent_items.contains(&id) {
                    continue;
                }
                match verdict {
                    Some(true) => {
                        checked.verified_sets.insert(id, set);
                        checked.rows.insert(id, row);
                    }
                    Some(false) => {}
                    None => {
                        checked.unchecked.insert(id, row);
                    }
                }
            }
        }
        Ok(checked)
    };
    match turn_left() {
        Some(_) => resolve_in_turn(),
        None => in_turn(limit, resolve_in_turn),
    }
}

fn album_rows(server: &Server, ids: &[Uuid]) -> Result<HashMap<Uuid, Value>, Failure> {
    let policy = server.visibility()?;
    policy.retry_absent();
    let mut seen = HashSet::new();
    let ids: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let mut result = HashMap::new();
    for chunk in ids.chunks(PAGE) {
        let keys = chunk
            .iter()
            .map(|id| id.simple().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let reply = server.get(
            "/Items",
            &[
                ("ids", &keys),
                ("enableUserData", "false"),
                ("fields", SAVED_FIELDS),
                ("collapseBoxSetItems", "false"),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let mut rows = reply["Items"]
            .as_array()
            .filter(|rows| rows.len() <= PAGE)
            .ok_or(Failure::InvalidReply)?
            .clone();
        policy.prepare_found(server, &rows)?;
        for mut row in rows.drain(..) {
            let id = Uuid::parse_str(field(&row, "Id")?).map_err(|_| Failure::InvalidReply)?;
            if !chunk.contains(&id) || row["IsFolder"] == true {
                return Err(Failure::Denied);
            }
            if !policy.permits_found(&row) {
                if !policy.eligible(&row) {
                    return Err(Failure::Denied);
                }
                continue;
            }
            if !policy.permits_poster(&row) {
                row["ImageTags"] = Value::Null;
                row["BackdropImageTags"] = Value::Null;
            }
            if result.insert(id, row).is_some() {
                return Err(Failure::InvalidReply);
            }
        }
    }
    Ok(result)
}

/// [`checked_rows`] without the titles that the server has no more. A closed one reads the same.
fn listed_rows(
    server: &Arc<Server>,
    ids: &[Uuid],
    refused: Refused,
) -> Result<CheckedRows, Failure> {
    let mut checked =
        checked_rows(server, ids, refused, CheckMode::Cached).map_err(|error| match error {
            Failure::Denied => Failure::NotListed,
            other => other,
        })?;
    let missing = server
        .visibility()?
        .confirm_titles(server, checked.rows.keys().copied())?;
    checked.rows.retain(|id, _| !missing.contains(id));
    checked.verified_sets.retain(|id, _| !missing.contains(id));
    Ok(checked)
}

/// Whether the content policy in force lets the account see `item`.
pub(in crate::jellyfin) fn allows(server: &Arc<Server>, item: Uuid) -> Result<bool, Failure> {
    let policy = server.visibility()?;
    let folders = policy.folders();
    let mode = if policy.restricted() || folders.waiting() || folders.hides_some() {
        CheckMode::Cached
    } else {
        CheckMode::RowOnly
    };
    let checked = checked_rows(server, &[item], Refused::LeftOut, mode)?;
    if checked.unchecked.contains_key(&item) {
        return Err(Failure::Unavailable);
    }
    Ok(checked.rows.contains_key(&item))
}

fn versions(row: &Value) -> Result<&[Value], Failure> {
    row["MediaSources"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Failure::NoDirectPlay)
}

/// The reference of a row brought back from the last start that nobody
/// authorized yet. Another profile's row refuses the whole save: a playlist
/// with it would be hidden from this viewer and could never be prepared.
fn unauthorized(location: &str, profile: &str) -> Result<Pin, Failure> {
    if !super::is_resume_placeholder(location) {
        return Err(Failure::InvalidRequest);
    }
    let (owner, item, edition) = super::resume_pin(location).ok_or(Failure::InvalidRequest)?;
    if owner != profile {
        return Err(Failure::OtherProfile);
    }
    Ok(Pin::new(item, &edition, ""))
}

/// Resolve pins for the actual edited album order, or the session's existing
/// Jellyfin rows followed by the server's separate Play Next tail. A row that
/// is unavailable now keeps its place and its exact reference.
pub(in crate::jellyfin) fn capture(
    client: &Jellyfin,
    server: &Arc<Server>,
    streams: Vec<String>,
    album: Option<Album>,
) -> Result<Value, Failure> {
    let policy = server.visibility()?;
    let profile = &client
        .viewing
        .playlist_profile(&policy)
        .ok_or(Failure::InvalidRequest)?;
    let mut entries = Vec::new();
    let mut omitted = Vec::new();
    if let Some(album) = album {
        if !streams.is_empty() || !(1..=MAX_ENTRIES).contains(&album.tracks.len()) {
            return Err(Failure::InvalidRequest);
        }
        let allowed = client
            .catalogue
            .music_tracks(album.root, album.parent)?
            .into_iter()
            .filter_map(|row| Uuid::parse_str(row["id"].as_str()?).ok())
            .collect::<HashSet<_>>();
        if !album.tracks.iter().all(|id| allowed.contains(id)) {
            return Err(Failure::InvalidRequest);
        }
        let rows = album_rows(server, &album.tracks)?;
        for item in album.tracks {
            let row = rows.get(&item).ok_or(Failure::Unavailable)?;
            let [original] = versions(row)? else {
                return Err(Failure::NoDirectPlay);
            };
            if row["Type"] != "Audio" {
                return Err(Failure::NoDirectPlay);
            }
            let edition = file_source_id(original).ok_or(Failure::NoDirectPlay)?;
            entries.push(Pin::new(item, edition, field(row, "Name")?).entry(profile)?);
        }
    } else {
        if streams.len() + client.queue.entries().len() > MAX_ENTRIES {
            return Err(Failure::InvalidRequest);
        }
        let hidden_id = |id: &str| {
            !policy.shows_all() && !policy.folders().waiting() && policy.folders().hides(id)
        };
        for (index, location) in streams.into_iter().enumerate() {
            let pin = client
                .handoff
                .as_ref()
                .filter(|active| active.0 == location)
                .and_then(|active| active.1.clone())
                .map(|mut pin| {
                    if hidden_id(&pin.item.simple().to_string()) {
                        pin.title.clear();
                    }
                    pin
                })
                .or_else(|| {
                    let ticket =
                        ticket(&location).filter(|t| t.server.ptr_eq(&Arc::downgrade(server)))?;
                    // On the screen an unproved or newly hidden title says nothing that may go to disk.
                    let title = ticket.visible_title(false).unwrap_or("");
                    Some(Pin::new(ticket.pin.item, &ticket.pin.edition, title))
                });
            let pin = match pin {
                Some(pin) => pin,
                None => unauthorized(&location, profile)?,
            };
            // Saved playlists require an exact file. A waiting album row may
            // still have only an item ID, so leave that row in the live queue.
            if pin.edition == ALBUM_ORIGINAL {
                omitted.push(index);
            } else {
                entries.push(pin.entry(profile)?);
            }
        }
        for entry in client.queue.entries() {
            let item = Uuid::parse_str(&entry.id).map_err(|_| Failure::InvalidRequest)?;
            let title = if hidden_id(&item.simple().to_string()) {
                ""
            } else {
                field(&entry.row, "title")?
            };
            entries.push(Pin::new(item, &entry.version, title).entry(profile)?);
        }
    }
    let mut reply = json!({"playlistEntries":entries});
    if !omitted.is_empty() {
        reply["playlistOmitted"] = json!(omitted);
    }
    Ok(reply)
}

/// References to videos picked in a list, whatever plays now. A title without
/// exactly one playable file is left out: nothing here chooses an edition for
/// the viewer. Only visible videos can be named in the version notice.
pub(in crate::jellyfin) fn capture_videos(
    client: &Jellyfin,
    server: &Arc<Server>,
    videos: Vec<Uuid>,
) -> Result<Value, Failure> {
    let policy = server.visibility()?;
    let profile = &client
        .viewing
        .playlist_profile(&policy)
        .ok_or(Failure::InvalidRequest)?;
    if !(1..=MAX_ENTRIES).contains(&videos.len()) {
        return Err(Failure::InvalidRequest);
    }
    let checked = checked_rows(server, &videos, Refused::Fails, CheckMode::Cached)?;
    let mut entries = Vec::new();
    let mut version_choices = Vec::new();
    for item in videos {
        let (row, verified) = if let Some(row) = checked.rows.get(&item) {
            (row, true)
        } else if let Some(row) = checked.unchecked.get(&item) {
            (row, false)
        } else {
            continue;
        };
        if !is_video_row(row) {
            continue;
        }
        let Ok(files) = versions(row) else { continue };
        let [original] = files else {
            if verified
                && files.len() > 1
                && let Ok(title) = field(row, "Name")
            {
                version_choices.push(json!({"item":item,"label":title}));
            }
            continue;
        };
        let Some(edition) = file_source_id(original) else {
            continue;
        };
        // The same check as when the playlist opens, so that one title which
        // cannot play never closes the whole playlist.
        if let Ok(Some(video)) = resolve(Some(row), edition) {
            let title = if verified { video.title } else { "" };
            entries.push(Pin::new(item, edition, title).entry(profile)?);
        }
    }
    Ok(json!({"playlistEntries":entries,"playlistVersionChoices":version_choices}))
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ready,
    Unavailable,
    Restored,
}

#[derive(Clone, Copy)]
enum OpenError {
    Closed,
    Missing,
    /// The server did not answer, or had no time. It says nothing about the title.
    Away,
    /// The folders above the row could not be checked right now.
    Unchecked,
}

#[derive(Clone)]
struct Ticket {
    profile: String,
    pin: Pin,
    artwork: Option<Arc<Value>>,
    music: bool,
    state: State,
    /// The film had opened, and the decoder asks for it again. When the viewer signs out before the server
    /// answers, its last place is still to be saved.
    asked_again: bool,
    open_error: Option<OpenError>,
    /// This row was unchecked while its policy was waiting for the first folder list.
    pending_folders: Option<Weak<HiddenFolders>>,
    /// Who has the place in this film, as the list of the server described its file.
    place: Option<PlaceOf>,
    /// The tracks that were chosen on the page of the film. They are kept here and written nowhere.
    chosen: Option<Chosen>,
    /// Those that the server has not told the addresses of yet.
    wanted: Option<options::Selection>,
    /// The viewer added it with Play Next. It lives on its own, and no replacement of the queue ends it.
    own: Option<Arc<()>>,
    /// A new content policy has not looked at it yet. Until then it says nothing and opens nothing.
    held: bool,
    /// How often the player has changed the rules since the row is there, and how many of these changes
    /// the client had heard of when its last policy began. The end of an earlier one releases nothing.
    changes: (u64, u64),
    /// Goes up with each policy. An open that began before does not write over what came since.
    policies: u64,
    /// The `HiddenFolders` set generation in force when this row was verified.
    verified_set: u64,
    /// The client that gave it out.
    client: Weak<()>,
    server: Weak<Server>,
    scope: Weak<()>,
}

#[derive(Clone)]
struct Chosen {
    selection: options::Selection,
    /// A subtitle file that it names lives as long as this.
    initial: Arc<options::Initial>,
    /// `initial` names one of them by its address.
    audio: Vec<AudioChoice>,
}

fn registry() -> MutexGuard<'static, HashMap<String, Ticket>> {
    static MAP: LazyLock<Mutex<HashMap<String, Ticket>>> = LazyLock::new(Mutex::default);
    MAP.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ticket(location: &str) -> Option<Ticket> {
    let ticket = registry().get(location).cloned()?;
    (!ticket.held && ticket.lives()).then_some(ticket)
}

pub fn is_saved_playlist_stream(location: &str) -> bool {
    is_direct_play(location) && ticket(location).is_some()
}

/// Only a live, unresolved occurrence may be skipped by automatic advance.
pub fn is_unavailable_playlist_stream(location: &str) -> bool {
    is_direct_play(location)
        && (ticket(location).is_some_and(|t| t.state == State::Unavailable)
            || super::is_resume_placeholder(location))
}

/// The film, when the viewer added this row with Play Next. It follows whatever plays: a queue that
/// takes the place of the one it stands in does not take it away (#1827). Also while a new policy is on
/// its way: this only tells one film from another.
pub fn added_film(location: &str) -> Option<String> {
    let map = registry();
    let entry = map.get(location)?;
    (entry.own.is_some() && entry.lives()).then(|| entry.pin.item.simple().to_string())
}

/// The viewer has changed the rules, and the client will hear of it once it is free. Until it has
/// looked at these rows of Play Next they say nothing and open nothing.
pub fn hold_added_rows<'a>(locations: impl Iterator<Item = &'a str>) {
    let mut map = registry();
    for location in locations {
        if let Some(entry) = map.get_mut(location).filter(|entry| entry.own.is_some()) {
            entry.held = true;
            entry.changes.0 += 1;
            entry.policies += 1;
        }
    }
}

/// Whether the row opens with a sound that was chosen on the page of the film, and with subtitles. What
/// was picked in the film before it does not go before that. An unresolved choice only counts
/// once the pre-load retry or a policy refresh has resolved it.
pub fn names_tracks(location: &str) -> (bool, bool) {
    let map = registry();
    let chosen = map.get(location).and_then(|entry| entry.chosen.as_ref());
    chosen.map_or((false, false), |chosen| chosen.selection.names())
}

/// The tracks that were chosen on the page of a film of Play Next, for when its row gets another
/// address. They stay in memory.
#[derive(Clone)]
pub struct RowTracks(options::Selection);

impl std::fmt::Debug for RowTracks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowTracks")
    }
}

pub fn row_tracks(location: &str) -> Option<RowTracks> {
    let map = registry();
    map.get(location)?.selection().cloned().map(RowTracks)
}

/// Choose them once more for the address that the row has now. Asks the server.
/// The selection stays pending if it cannot be resolved yet.
pub fn choose_row_tracks(location: &str, tracks: &RowTracks) -> bool {
    let before = {
        let mut map = registry();
        let Some(entry) = map.get_mut(location).filter(|entry| entry.lives()) else {
            return false;
        };
        entry.wanted = Some(tracks.0.clone());
        entry.clone()
    };
    !before.held
        && before.state == State::Ready
        && resolve_row_tracks(location, before, &tracks.0, false, || false)
}

pub fn needs_track_retry(location: &str) -> bool {
    ticket(location).is_some_and(|entry| entry.wanted.is_some())
}

pub(super) fn retry_row_tracks(location: &str, cancelled: impl Fn() -> bool) {
    let Some(before) = ticket(location) else {
        return;
    };
    if let Some(selection) = before.wanted.clone() {
        resolve_row_tracks(location, before, &selection, true, cancelled);
    }
}

fn resolve_row_tracks(
    location: &str,
    before: Ticket,
    selection: &options::Selection,
    recheck: bool,
    cancelled: impl Fn() -> bool,
) -> bool {
    let Some(server) = before.server.upgrade() else {
        return false;
    };
    let pin = &before.pin;
    if cancelled() || (recheck && !matches!(visible_row_fresh(&server, pin.item), Ok(Some(_)))) {
        return false;
    }
    if cancelled() {
        return false;
    }
    let Ok((initial, audio)) = options::chosen(&server, pin.item, &pin.edition, selection) else {
        return false;
    };
    let mut map = registry();
    let Some(entry) = map.get_mut(location).filter(|entry| {
        !cancelled()
            && !entry.held
            && entry.policies == before.policies
            && entry.wanted.as_ref() == Some(selection)
            && entry.lives()
            && !hidden_since(entry)
    }) else {
        return false;
    };
    entry.wanted = None;
    entry.chosen = Some(Chosen {
        selection: selection.clone(),
        initial: Arc::new(initial),
        audio,
    });
    true
}

/// Whether the row of Play Next is still one of this client, also while a new policy is on its way.
/// It ends with the account and with a private session.
pub fn added_row_lives(location: &str) -> bool {
    registry()
        .get(location)
        .is_some_and(|entry| entry.own.is_some() && entry.lives())
}

/// The row came back from the last start, where it was one of Play Next. From now on it is again.
pub fn add_row(location: &str) -> bool {
    let mut map = registry();
    let Some(entry) = map.get_mut(location).filter(|entry| entry.lives()) else {
        return false;
    };
    entry.keep();
    true
}

/// The row of Play Next has left the queue.
pub fn release_added_row(location: &str) {
    let mut map = registry();
    let added = map.get(location).is_some_and(|entry| entry.own.is_some());
    let released = added.then(|| map.remove(location));
    drop(map);
    drop(released); // its subtitle file goes from the disk
}

type Watcher = dyn Fn() + Send + Sync;

fn watchers() -> MutexGuard<'static, Vec<Weak<Watcher>>> {
    static WATCHERS: Mutex<Vec<Weak<Watcher>>> = Mutex::new(Vec::new());
    WATCHERS.lock().unwrap_or_else(PoisonError::into_inner)
}

static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Calls `watcher` when a content policy, a private session or the end of a sign-in has changed what
/// the rows of Play Next are. It must not ask the client, which can be busy with that.
pub fn watch_rows(watcher: &Arc<Watcher>) {
    let mut all = watchers();
    all.retain(|it| it.strong_count() > 0);
    all.push(Arc::downgrade(watcher));
}

/// Another number than before when they have changed.
pub fn row_changes() -> u64 {
    CHANGES.load(Ordering::SeqCst)
}

pub(in crate::jellyfin) fn rows_changed() {
    CHANGES.fetch_add(1, Ordering::SeqCst);
    let all: Vec<_> = watchers().iter().filter_map(Weak::upgrade).collect();
    for watcher in all {
        watcher();
    }
}

/// Only the account schedule stops automatic advance through a saved queue.
pub fn saved_account_closed(location: &str) -> bool {
    ticket(location).is_some_and(|entry| matches!(entry.open_error, Some(OpenError::Closed)))
        || super::music::song(location).is_some_and(|song| song.account_closed)
}

/// Why a row that is unavailable did not open, in few words. A title that is gone, one in a library
/// that is closed to the account and one that the content policy hides read the same. So does a
/// sign-in that has ended: the server answers 401 for a closed library as well (#1822).
pub fn unavailable_reason(location: &str) -> &'static str {
    match ticket(location).and_then(|entry| entry.open_error) {
        Some(OpenError::Away) => "Jellyfin server unavailable",
        Some(OpenError::Unchecked) => "Jellyfin check unavailable",
        _ => "Jellyfin item unavailable",
    }
}

/// The card of a row whose server is away or whose folders could not be checked. Kept apart from
/// [`saved_open_failure`]: nobody has refused the title, so the queue does not go on past it.
pub fn server_unavailable(
    location: &str,
) -> Option<crate::playback_failure::PlaybackFailureDiagnostic> {
    let message = match ticket(location)?.open_error? {
        OpenError::Away => "The Jellyfin server is unavailable. You can retry or choose another.",
        OpenError::Unchecked => {
            "Could not check this Jellyfin title. You can retry or choose another."
        }
        OpenError::Closed | OpenError::Missing => return None,
    };
    Some(crate::playback_failure::PlaybackFailureDiagnostic {
        message: message.into(),
        ..crate::playback_failure::PlaybackFailureDiagnostic::application(message)
    })
}

/// A failed decoder request, including a missing row explicitly chosen by the viewer.
pub fn saved_open_failure(
    location: &str,
) -> Option<crate::playback_failure::PlaybackFailureDiagnostic> {
    use crate::playback_failure::PlaybackFailureDiagnostic;
    if !is_direct_play(location) {
        return None;
    }
    let reason = match ticket(location) {
        Some(ticket) => match ticket.open_error? {
            OpenError::Closed => Failure::AccountClosed.message(),
            OpenError::Missing => Failure::NotListed.message(),
            OpenError::Away | OpenError::Unchecked => return None,
        },
        None if super::music::song(location).is_some_and(|song| song.account_closed) => {
            Failure::AccountClosed.message()
        }
        // A film of the library that has been open before.
        None => super::again::refusal(location)?,
    };
    Some(PlaybackFailureDiagnostic {
        message: reason.into(),
        ..PlaybackFailureDiagnostic::application(reason)
    })
}

fn hidden_by_folders(server: &Server, item: Uuid) -> bool {
    server.visibility().is_ok_and(|policy| {
        !policy.shows_all()
            && !policy.folders().waiting()
            && policy.folders().hides(&item.simple().to_string())
    })
}

fn hidden_since(entry: &Ticket) -> bool {
    entry
        .server
        .upgrade()
        .is_some_and(|server| hidden_by_folders(&server, entry.pin.item))
}

pub(super) fn title(location: &str) -> Option<String> {
    ticket(location).and_then(|entry| entry.visible_title(false).map(str::to_owned))
}

/// Who has the place in the film of a saved row. Also of one that did not open: the server may have
/// been away, and nothing opens at that place before access to it is proved again.
pub(in crate::jellyfin) fn place_of(location: &str) -> Option<PlaceOf> {
    ticket(location)?.place
}

/// The title a row was shown with before it failed to open. None if it had none, or if the server
/// or the content policy hides the title since.
pub fn unavailable_title(location: &str) -> Option<String> {
    ticket(location)
        .filter(|entry| entry.state == State::Unavailable)
        .and_then(|entry| entry.visible_title(true).map(str::to_owned))
}

/// None for a row of a private session too, which has no profile: nothing of it is written down.
/// A row that a new policy has not looked at yet has one: the next start looks at it again.
pub(super) fn resume_pin(location: &str) -> Option<(String, Uuid, String)> {
    let map = registry();
    let entry = map.get(location)?;
    if entry.profile.is_empty() || !entry.lives() {
        return None;
    }
    let pin = &entry.pin;
    let edition = if entry.music && valid_media_source_id(&pin.edition) {
        format!("{ALBUM_FILE}{}", pin.edition)
    } else {
        pin.edition.clone()
    };
    Some((entry.profile.clone(), pin.item, edition))
}

/// How the engine loads a row whose tracks were chosen on the page of the film.
pub(super) fn chosen_tracks(location: &str) -> Option<Vec<(&'static str, String)>> {
    let chosen = ticket(location)?.chosen?;
    Some(chosen.initial.options.clone())
}

pub(in crate::jellyfin) fn is_music(location: &str) -> bool {
    let map = registry();
    let entry = map.get(location);
    entry.is_some_and(|entry| entry.music && !entry.held && entry.is_known())
}

struct Match<'a> {
    title: &'a str,
    music: bool,
    suffix: String,
}

/// A missing or inaccessible row keeps its pin. Malformed originals still reject the request.
fn resolve<'a>(row: Option<&'a Value>, edition: &str) -> Result<Option<Match<'a>>, Failure> {
    let Some(row) = row else { return Ok(None) };
    let title = field(row, "Name")?;
    let music = match row["Type"].as_str() {
        Some("Audio") => true,
        Some("Movie" | "Episode" | "Video" | "MusicVideo") => false,
        _ => return Err(Failure::NoDirectPlay),
    };
    let versions = versions(row)?;
    let mut selected = None;
    for source in versions {
        let id = field(source, "Id")?;
        if is_disc(source) {
            if id == edition {
                return Err(Failure::DiscImage);
            }
            // A disc folder may come without a container.
            continue;
        }
        field(source, "Protocol")?;
        let container = field(source, "Container")?;
        if !valid_media_source_id(id) {
            return Err(Failure::InvalidReply);
        }
        if id == edition {
            if selected.is_some() || file_source_id(source).is_none() {
                return Err(Failure::NoDirectPlay);
            }
            selected = Some(container);
        }
    }
    let Some(container) = selected else {
        return Ok(None);
    };
    let suffix = if music {
        format!(
            "Music.{}",
            music::container(container).ok_or(Failure::NoDirectPlay)?
        )
    } else {
        format!(
            "Jellyfin.{}",
            canonical_container(container).ok_or(Failure::NoDirectPlay)?
        )
    };
    Ok(Some(Match {
        title,
        music,
        suffix,
    }))
}

// Keep only image version digests from the authorized row. A playlist may
// start before any browser catalogue has been populated.
fn video_artwork(row: Option<&Value>) -> Option<Arc<Value>> {
    let mut tags = json!({});
    posters::project_artwork(row?, &mut tags);
    (tags["artwork"] == true).then(|| Arc::new(tags))
}

fn same_file(row: &Value, edition: &str) -> Option<same_file::SameFile> {
    let versions = versions(row).ok()?;
    let source = versions.iter().find(|source| source["Id"] == edition)?;
    Some(same_file::SameFile::of(source, versions.len() > 1))
}

struct Batch {
    id: Uuid,
    scope: Arc<()>,
    streams: Vec<String>,
}

// Resolve the album item only after the account and visibility checks. Bind
// the new ticket to the concrete edition so PlaybackInfo must still match.
fn listed_edition<'a>(row: Option<&'a Value>, edition: &'a str) -> Result<&'a str, Failure> {
    if !album_edition(edition) {
        return Ok(edition);
    }
    let Some(row) = row else { return Ok(edition) };
    if row["Type"] != "Audio" {
        return Err(Failure::NoDirectPlay);
    }
    if let Some(id) = edition.strip_prefix(ALBUM_FILE) {
        return Ok(id);
    }
    versions(row)?
        .iter()
        .find_map(|source| {
            music::container(source["Container"].as_str()?)?;
            file_source_id(source)
        })
        .ok_or(Failure::NoDirectPlay)
}

impl Batch {
    /// A row for each pin, and how many of them are discs. What `checked.rows` does not list has a
    /// row that opens nothing.
    fn of(
        server: &Arc<Server>,
        owner: &Owner<'_>,
        checked: &CheckedRows,
        pins: Vec<(Uuid, &String)>,
    ) -> Result<(Self, usize), Failure> {
        let rows = &checked.rows;
        let mut batch = Self {
            id: Uuid::new_v4(),
            scope: Arc::new(()),
            streams: Vec::new(),
        };
        let mut artwork = HashMap::new();
        let mut discs = 0;
        for (item, edition) in pins {
            let hidden_now = hidden_by_folders(server, item);
            let row = if hidden_now { None } else { rows.get(&item) };
            let listed = listed_edition(row, edition)
                .and_then(|id| resolve(row, id).map(|found| (id, found)));
            // Keep one occurrence per pin so the playhead and later rows stay aligned.
            let (edition, found) = match listed {
                Ok((id, Some(found))) => (id, Some(found)),
                Ok((_, None)) => (edition.as_str(), None),
                Err(Failure::NoDirectPlay | Failure::DiscImage | Failure::InvalidReply)
                    if album_edition(edition) =>
                {
                    (edition.as_str(), None)
                }
                // Automatic advance skips a disc; the other rows still play.
                Err(Failure::DiscImage) => {
                    discs += 1;
                    (edition.as_str(), None)
                }
                Err(error) => return Err(error),
            };
            let (title, music, suffix, state) = match found {
                Some(m) => (m.title, m.music, m.suffix, State::Ready),
                None => ("", false, "Unavailable".to_owned(), State::Unavailable),
            };
            let open_error = (state == State::Unavailable
                && !hidden_now
                && checked.unchecked.contains_key(&item))
            .then_some(OpenError::Unchecked);
            let verified_set = checked.verified_sets.get(&item).copied().unwrap_or(0);
            let location = format!("{PREFIX}{}/{suffix}", Uuid::new_v4().simple());
            let ticket = Ticket {
                profile: owner.profile.to_owned(),
                pin: Pin::new(item, edition, title),
                artwork: if state == State::Ready && !music {
                    artwork
                        .entry(item)
                        .or_insert_with(|| video_artwork(rows.get(&item)))
                        .clone()
                } else {
                    None
                },
                music,
                state,
                asked_again: false,
                open_error,
                pending_folders: open_error
                    .and(checked.pending_folders.as_ref())
                    .map(Arc::downgrade),
                place: if state == State::Ready && !music {
                    rows.get(&item)
                        .and_then(|row| same_file(row, edition))
                        .zip(owner.places)
                        .map(|(file, places)| places.place_of(item, file))
                } else {
                    None
                },
                chosen: None,
                wanted: None,
                own: None,
                held: false,
                changes: (0, 0),
                policies: 0,
                verified_set,
                client: owner.client.clone(),
                server: Arc::downgrade(server),
                scope: Arc::downgrade(&batch.scope),
            };
            registry().insert(location.clone(), ticket);
            if owner.places.is_some() {
                crate::jellyfin::films::given_out(&location, owner.account, item);
            }
            batch.streams.push(location);
        }
        // The folder worker may have finished before these tickets entered the registry.
        if let Some(folders) = &checked.pending_folders
            && folders.set() > 0
        {
            refresh_folder_titles(server, folders);
        }
        Ok((batch, discs))
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let mut map = registry();
        for location in &self.streams {
            if map.get(location).is_some_and(|entry| entry.own.is_none()) {
                map.remove(location);
            }
        }
    }
}

/// What the rows of Play Next that a client has given out end with.
#[derive(Default)]
struct Client(Arc<()>);

impl Client {
    fn added<'a>(
        &self,
        map: &'a mut HashMap<String, Ticket>,
    ) -> impl Iterator<Item = &'a mut Ticket> {
        let client = Arc::downgrade(&self.0);
        map.values_mut()
            .filter(move |entry| entry.own.is_some() && entry.client.ptr_eq(&client))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let client = Arc::downgrade(&self.0);
        let mut map = registry();
        let ended: Vec<_> = map
            .extract_if(|_, entry| entry.own.is_some() && entry.client.ptr_eq(&client))
            .collect();
        drop(map);
        if !ended.is_empty() {
            rows_changed();
        }
    }
}

/// Keep the playing batch valid until the session accepts a replacement.
/// Sign-out, visibility and private-mode transitions discard both batches.
#[derive(Default)]
pub(in crate::jellyfin) struct Playlists {
    /// More than one only when rows of the last start got their addresses beside a queue that plays.
    current: Vec<Batch>,
    staged: Option<Batch>,
    /// The films of Play Next (#1827) are in no batch. A replacement of the queue does not take them
    /// back: the ones that still wait follow it.
    client: Client,
}

/// What a row of a film is made of, beside the film.
struct Owner<'a> {
    /// Empty for a row that must not be written down.
    profile: &'a str,
    account: &'a str,
    /// None keeps no place in the film.
    places: Option<&'a Places>,
    client: Weak<()>,
}

impl Playlists {
    /// A row for the queue in front: this film in this edition, with the tracks chosen on its page.
    /// `profile`: None for a private session, or while there is none to keep a queue for.
    pub(in crate::jellyfin) fn add(
        &mut self,
        server: &Arc<Server>,
        places: &Places,
        account: &str,
        profile: Option<&str>,
        item: Uuid,
        (version, selection): (Option<String>, Option<options::Selection>),
    ) -> Result<Value, Failure> {
        let checked = listed_rows(server, &[item], Refused::Fails)?;
        if checked.unchecked.contains_key(&item) {
            return Err(Failure::FoldersUnavailable);
        }
        let edition = match version {
            Some(version) => version,
            None => field(&options::only_edition(server, item)?, "id")?.to_owned(),
        };
        let video = resolve(checked.rows.get(&item), &edition)?;
        if checked.rows.is_empty() {
            return Err(Failure::NotListed);
        }
        if video.is_none_or(|video| video.music) {
            return Err(Failure::NoDirectPlay);
        }
        let chosen = selection
            .map(|selection| {
                let (initial, audio) = options::chosen(server, item, &edition, &selection)?;
                Ok(Chosen {
                    selection,
                    initial: Arc::new(initial),
                    audio,
                })
            })
            .transpose()?;
        let owner = Owner {
            profile: profile.unwrap_or_default(),
            account,
            places: profile.map(|_| places),
            client: Arc::downgrade(&self.client.0),
        };
        let (batch, _) = Batch::of(server, &owner, &checked, vec![(item, &edition)])?;
        let stream = batch.streams[0].clone();
        if let Some(ticket) = registry().get_mut(&stream) {
            ticket.chosen = chosen;
            ticket.keep();
        }
        drop(batch);
        Ok(json!({"queueStream":stream}))
    }

    /// A new content policy comes. Only the films of Play Next go through it, and none of them says or
    /// opens anything before [`Self::recheck`] has seen it.
    pub(in crate::jellyfin) fn hold_added(&mut self) {
        self.current.clear();
        self.staged = None;
        let mut held = false;
        for entry in self.client.added(&mut registry()) {
            entry.held = true;
            entry.changes.1 = entry.changes.0;
            entry.policies += 1;
            held = true;
        }
        if held {
            rows_changed();
        }
    }

    /// The policy in force allows a film, or its row says nothing about what it was and opens nothing
    /// until a later policy allows it. An error leaves them held for the next policy.
    pub(in crate::jellyfin) fn recheck(
        &mut self,
        server: &Arc<Server>,
        profile: Option<&str>,
    ) -> Result<(), Failure> {
        let mut seen = HashSet::new();
        let mut items: Vec<_> = self
            .client
            .added(&mut registry())
            .map(|entry| entry.pin.item)
            .collect();
        items.retain(|item| seen.insert(*item));
        if items.is_empty() {
            return Ok(());
        }
        let (checked, away) = allowed_rows(server, &items)?;
        for entry in self.client.added(&mut registry()) {
            if entry.changes.0 != entry.changes.1 {
                continue; // the viewer has changed the rules once more, and the next policy looks at it
            }
            entry.held = false;
            entry.policies += 1;
            entry.profile = profile.unwrap_or_default().to_owned();
            entry.open_error = None;
            let item = entry.pin.item;
            let hidden_now = hidden_by_folders(server, item);
            let row = if hidden_now {
                None
            } else {
                checked.rows.get(&item)
            };
            if let Ok(Some(found)) = resolve(row, &entry.pin.edition)
                && !found.music
            {
                entry.pin = Pin::new(item, &entry.pin.edition, found.title);
                entry.artwork = video_artwork(row);
                entry.verified_set = checked.verified_sets.get(&item).copied().unwrap_or(0);
                entry.state = State::Ready;
                continue;
            }
            entry.withdraw();
            entry.pin.title.clear();
            entry.open_error = if away.contains(&item) {
                Some(OpenError::Away)
            } else if !hidden_now && checked.unchecked.contains_key(&item) {
                Some(OpenError::Unchecked)
            } else {
                None
            };
        }
        self.choose_wanted();
        Ok(())
    }

    /// The tracks of the page for the films that could not have them before.
    fn choose_wanted(&self) {
        let client = Arc::downgrade(&self.client.0);
        let wanted: Vec<_> = registry()
            .iter()
            .filter(|(_, entry)| entry.own.is_some() && entry.client.ptr_eq(&client))
            .filter(|(_, entry)| !entry.held && entry.state == State::Ready)
            .filter_map(|(row, entry)| Some((row.clone(), RowTracks(entry.wanted.clone()?))))
            .collect();
        for (row, tracks) in wanted {
            choose_row_tracks(&row, &tracks);
        }
    }

    pub(in crate::jellyfin) fn prepare(
        &mut self,
        server: &Arc<Server>,
        places: &Places,
        account: &str,
        profile: &str,
        sources: Vec<PlaylistSource>,
        // One film that is refused now keeps none of the others from opening.
        one_by_one: bool,
    ) -> Result<Value, Failure> {
        if !(1..=MAX_ENTRIES).contains(&sources.len()) {
            return Err(Failure::InvalidRequest);
        }
        let mut pins = Vec::with_capacity(sources.len());
        for source in &sources {
            let PlaylistSource::Jellyfin {
                profile: owner,
                item,
                edition,
            } = source
            else {
                return Err(Failure::InvalidRequest);
            };
            if owner != profile || !source.valid_with_album(true) {
                return Err(Failure::InvalidRequest);
            }
            pins.push((*item, edition));
        }
        let ids = pins.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let checked = if one_by_one {
            let (checked, away) = allowed_rows(server, &ids)?;
            if !away.is_empty() {
                return Err(Failure::Unavailable); // asked again once the server is there
            }
            checked
        } else {
            listed_rows(server, &ids, Refused::Fails)?
        };
        let owner = Owner {
            profile,
            account,
            places: Some(places),
            client: Arc::downgrade(&self.client.0),
        };
        let (batch, discs) = Batch::of(server, &owner, &checked, pins)?;
        if discs == sources.len() {
            return Err(Failure::DiscImage);
        }
        let reply = json!({"playlistBatch":batch.id,"playlistStreams":batch.streams});
        self.staged = Some(batch);
        Ok(reply)
    }

    /// The queue of the folder that `opened` (profile, item, edition) was chosen in. A video
    /// that cannot be played as it is stays out of it.
    pub(in crate::jellyfin) fn prepare_folder(
        &mut self,
        server: &Arc<Server>,
        places: &Places,
        account: &str,
        profile: &str,
        videos: &[Uuid],
        opened: (String, Uuid, String),
    ) -> Result<Value, Failure> {
        let (_, chosen, chosen_edition) = opened;
        if !(2..=MAX_FOLDER).contains(&videos.len()) || !videos.contains(&chosen) {
            return Err(Failure::InvalidRequest);
        }
        let mut checked = checked_rows(server, videos, Refused::Fails, CheckMode::Cached)?;
        if checked.unchecked.contains_key(&chosen) {
            let mut chosen_checked =
                checked_rows(server, &[chosen], Refused::Fails, CheckMode::Cached)?;
            if let Some(row) = chosen_checked.rows.remove(&chosen) {
                checked.unchecked.remove(&chosen);
                if let Some(set) = chosen_checked.verified_sets.remove(&chosen) {
                    checked.verified_sets.insert(chosen, set);
                }
                checked.rows.insert(chosen, row);
            } else if !chosen_checked.unchecked.contains_key(&chosen) {
                checked.unchecked.remove(&chosen);
            }
        }
        if checked.unchecked.contains_key(&chosen) {
            return Err(Failure::FoldersUnavailable);
        }
        if !checked.rows.contains_key(&chosen) {
            return Err(Failure::NotListed);
        }
        let mut seen = HashSet::new();
        let mut index = None;
        let mut sources = Vec::new();
        for item in videos.iter().copied().filter(|item| seen.insert(*item)) {
            let row = checked
                .rows
                .get(&item)
                .or_else(|| checked.unchecked.get(&item));
            let plays = |edition: &str| matches!(resolve(row, edition), Ok(Some(m)) if !m.music);
            let edition = if item == chosen {
                Some(chosen_edition.as_str()).filter(|edition| plays(edition))
            } else {
                row.and_then(|row| versions(row).ok())
                    .into_iter()
                    .flatten()
                    .filter_map(file_source_id)
                    .find(|edition| plays(edition))
            };
            let Some(edition) = edition else { continue };
            if item == chosen {
                index = Some(sources.len());
            }
            sources.push(PlaylistSource::Jellyfin {
                profile: profile.to_owned(),
                item,
                edition: edition.to_owned(),
            });
        }
        let index = index
            .filter(|_| sources.len() > 1)
            .ok_or(Failure::NoDirectPlay)?;
        let mut reply = self.prepare(server, places, account, profile, sources, false)?;
        // It may have gone between the two answers.
        if reply["playlistStreams"][index]
            .as_str()
            .is_none_or(is_unavailable_playlist_stream)
        {
            return Err(Failure::NotListed);
        }
        reply["playlistIndex"] = index.into();
        Ok(reply)
    }

    // A row in a saved file is not an artwork grant. Match this batch,
    // account and exact live decoder occurrence, including on cache hits.
    fn current_artwork(&self, server: &Arc<Server>, location: &str) -> Option<(Uuid, Arc<Value>)> {
        let entry = ticket(location)?;
        let of = |batch: &Batch| entry.scope.ptr_eq(&Arc::downgrade(&batch.scope));
        let added = entry.own.is_some() && entry.client.ptr_eq(&Arc::downgrade(&self.client.0));
        let (reader, item) = subtitles::subtitle_source(location)?;
        if !(added || self.current.iter().any(of))
            || !entry.server.ptr_eq(&Arc::downgrade(server))
            || !Arc::ptr_eq(&reader, server)
            || item != entry.pin.item
            || entry.music
            || entry.state == State::Unavailable
            || hidden_since(&entry)
        {
            return None;
        }
        Some((item, entry.artwork?))
    }

    pub(in crate::jellyfin) fn thumbnail(
        &self,
        server: &Arc<Server>,
        location: &str,
        cache: Option<&posters::Cache>,
    ) -> Result<Option<String>, Failure> {
        let Some((item, tags)) = self.current_artwork(server, location) else {
            return Ok(None);
        };
        let image = posters::video_thumbnail(server, &item.simple().to_string(), &tags, cache)?;
        Ok(image.filter(|_| {
            self.current_artwork(server, location)
                .is_some_and(|(_, current)| Arc::ptr_eq(&tags, &current))
        }))
    }

    pub(in crate::jellyfin) fn activate(&mut self, id: Uuid) -> Result<Value, Failure> {
        if self.staged.as_ref().is_none_or(|b| b.id != id) {
            return Err(Failure::InvalidRequest);
        }
        self.current = self.staged.take().into_iter().collect();
        Ok(json!({}))
    }

    /// The rows of the last start have their addresses. What plays may be a row of another queue.
    pub(in crate::jellyfin) fn activate_beside(&mut self) {
        self.current.extend(self.staged.take());
    }
}

/// [`listed_rows`] of what the policy allows, and the titles that the server said nothing about. One
/// that is hidden does not hide the others.
fn allowed_rows(
    server: &Arc<Server>,
    items: &[Uuid],
) -> Result<(CheckedRows, HashSet<Uuid>), Failure> {
    let mut checked = CheckedRows::default();
    let mut away = HashSet::new();
    // The half that a title with a broken answer stands in is asked for again in halves.
    let mut owed = vec![items];
    while let Some(asked) = owed.pop() {
        match listed_rows(server, asked, Refused::LeftOut) {
            Ok(found) => {
                checked.rows.extend(found.rows);
                checked.unchecked.extend(found.unchecked);
                checked.verified_sets.extend(found.verified_sets);
                checked.pending_folders = checked.pending_folders.or(found.pending_folders);
            }
            Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
            Err(Failure::Unavailable | Failure::RateLimited) => {
                // Each of the others would wait as long for nothing.
                away.extend(items.iter().filter(|item| {
                    !checked.rows.contains_key(item) && !checked.unchecked.contains_key(item)
                }));
                break;
            }
            Err(_) if asked.len() > 1 => {
                let (first, second) = asked.split_at(asked.len() / 2);
                owed.extend([second, first]);
            }
            Err(_) => {}
        }
    }
    Ok((checked, away))
}

/// Recheck the incomplete batch after its first full folder list. Claim each ticket once
/// so completion and concurrent batch registration can both schedule this work.
pub(in crate::jellyfin) fn refresh_folder_titles(
    server: &Arc<Server>,
    folders: &Arc<HiddenFolders>,
) {
    let server = Arc::clone(server);
    let folders = Arc::clone(folders);
    let _ = std::thread::Builder::new()
        .name("okp-jf-queue-titles".to_owned())
        .spawn(move || refresh_folder_titles_now(&server, &folders));
}

fn refresh_folder_titles_now(server: &Arc<Server>, folders: &Arc<HiddenFolders>) {
    let Ok(policy) = server.visibility() else {
        return;
    };
    if !Arc::ptr_eq(policy.folders(), folders) || server.stopped() {
        return;
    }
    let set = folders.set();
    let pending = Arc::downgrade(folders);
    let owner = Arc::downgrade(server);
    let rows: Vec<_> = registry()
        .iter_mut()
        .filter(|(_, entry)| {
            entry.server.ptr_eq(&owner)
                && entry
                    .pending_folders
                    .as_ref()
                    .is_some_and(|f| f.ptr_eq(&pending))
                && entry.lives()
                && !entry.held
                && matches!(entry.open_error, Some(OpenError::Unchecked))
        })
        .map(|(location, entry)| {
            entry.pending_folders = None;
            (location.clone(), entry.policies, entry.pin.item)
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    let ids: Vec<_> = rows.iter().map(|(_, _, item)| *item).collect();
    let Ok((checked, away)) = allowed_rows(server, &ids) else {
        return;
    };

    let mut changed = false;
    let mut map = registry();
    if folders.set() != set
        || !server
            .visibility()
            .is_ok_and(|current| Arc::ptr_eq(&current, &policy))
    {
        return;
    }
    for (location, policies, item) in rows {
        let Some(entry) = map.get_mut(&location).filter(|entry| {
            entry.policies == policies
                && !entry.held
                && entry.lives()
                && matches!(entry.open_error, Some(OpenError::Unchecked))
        }) else {
            continue;
        };
        if checked.unchecked.contains_key(&item) || away.contains(&item) {
            continue;
        }
        let row = checked.rows.get(&item).filter(|_| !hidden_since(entry));
        let Ok(listed) = listed_edition(row, &entry.pin.edition)
            .and_then(|edition| resolve(row, edition).map(|found| (edition, found)))
        else {
            continue;
        };
        if let (edition, Some(found)) = listed {
            entry.pin = Pin::new(item, edition, found.title);
            // Publish the label. The decoder still verifies everything on open.
            entry.state = State::Restored;
            entry.music = found.music;
        }
        entry.open_error = None;
        changed = true;
    }
    drop(map);
    if changed {
        rows_changed();
    }
}

impl Ticket {
    fn lives(&self) -> bool {
        let server = self.server.upgrade();
        self.is_known() && server.is_some_and(|server| !server.stopped())
    }

    /// Its place may be saved. That is so a little longer than it opens: see [`SignOut`].
    ///
    /// [`SignOut`]: crate::jellyfin::SignOut
    fn is_known(&self) -> bool {
        let server = self.server.upgrade();
        self.scope.strong_count() > 0 && server.is_some_and(|server| !server.closed())
    }

    fn visible_title(&self, allow_unavailable: bool) -> Option<&str> {
        if (!allow_unavailable && self.state == State::Unavailable) || hidden_since(self) {
            return None;
        }
        let title = self.pin.title.as_str();
        (!title.is_empty()).then_some(title)
    }

    /// The tracks of the page, whether the server has told their addresses or not.
    fn selection(&self) -> Option<&options::Selection> {
        let chosen = self.chosen.as_ref().map(|chosen| &chosen.selection);
        chosen.or(self.wanted.as_ref())
    }

    fn keep(&mut self) {
        let own = Arc::new(());
        self.scope = Arc::downgrade(&own);
        self.own = Some(own);
    }

    /// Keep the row and its exact pin, but grant nothing until an explicit Retry
    /// proves membership and the edition again.
    fn withdraw(&mut self) {
        self.state = State::Unavailable;
        self.pending_folders = None;
        self.asked_again = false;
        self.artwork = None;
        self.music = false;
    }
}

/// The film of a saved row that `server` opened, or will open.
fn film(server: &Arc<Server>, stream: &str) -> Option<Ticket> {
    let entry = registry().get(stream).cloned()?;
    let known = !entry.held && entry.is_known();
    Some(entry).filter(|entry| {
        known
            && !entry.music
            && (entry.state != State::Unavailable || entry.asked_again && server.stopped())
            && entry.server.ptr_eq(&Arc::downgrade(server))
    })
}

/// Whether [`follow`] would ask the server about `stream`.
pub(in crate::jellyfin) fn can_follow(server: &Arc<Server>, stream: &str) -> bool {
    film(server, stream).is_some()
}

/// A shell says where the playhead of `stream` is. A film of a saved row was opened by the
/// decoder, which knows no account to keep places for: follow it from its first sample.
pub(in crate::jellyfin) fn follow(
    server: &Arc<Server>,
    viewing: &mut crate::jellyfin::viewing::Viewing,
    stream: &str,
) -> Result<(), Failure> {
    let Some(ticket) = film(server, stream) else {
        return Ok(());
    };
    let info = server.playback_info(ticket.pin.item)?;
    // Meanwhile the decoder may have heard that the account does not get the film any more.
    if server.stopped() && film(server, stream).is_none() {
        return Err(Failure::NotListed);
    }
    follow_edition(
        server,
        viewing,
        stream,
        &info,
        (ticket.pin.item, &ticket.pin.edition),
        &json!({}),
    )
}

/// The server refuses the row while it is asked for something else.
#[cfg(test)]
pub(in crate::jellyfin) fn refuse(stream: &str) {
    registry().get_mut(stream).unwrap().withdraw();
}

/// Keep the places of `stream`, which is this edition of the item that `info` tells the files of.
/// `row`: what is known of it.
pub(super) fn follow_edition(
    server: &Arc<Server>,
    viewing: &mut crate::jellyfin::viewing::Viewing,
    stream: &str,
    info: &Value,
    (item, edition): (Uuid, &str),
    row: &Value,
) -> Result<(), Failure> {
    let sources = info["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    let source = sources
        .iter()
        .find(|source| source["Id"] == edition && eligible(source))
        .ok_or(Failure::NoDirectPlay)?;
    let original = crate::jellyfin::viewing::Original {
        item,
        row,
        source,
        multiple: sources.len() != 1,
        length: source["Size"].as_u64().unwrap_or(0),
    };
    viewing.open(server, original, &mut json!({"stream":stream}))
}

/// Runs on the decoder worker. Reuse Direct Play's exact PlaybackInfo,
/// stream and range checks, without creating viewing/reporting grants.
pub(super) fn open(location: &str) -> Option<Pending> {
    let before = registry().get(location).map(|entry| entry.policies);
    let error = match reopen(location) {
        Ok(entry) => return Some(entry),
        Err(error) => error,
    };
    // The answer to a question from before a new policy says nothing about the row. Nor does a
    // sign-out: the row opens nothing, but its last place is still to be saved.
    if let Some(entry) = registry()
        .get_mut(location)
        .filter(|entry| Some(entry.policies) == before)
    {
        let lives = entry.lives(); // once: the viewer may sign out meanwhile
        if refuses(&error) {
            entry.asked_again = false;
            if !lives {
                entry.withdraw(); // a row that had not been open before, too
            }
        }
        if entry.held || !lives {
            return None;
        }
        entry.open_error = match error {
            Failure::AccountClosed => Some(OpenError::Closed),
            _ => {
                entry.withdraw();
                if !says_nothing_of_access(&error) || hidden_since(entry) {
                    entry.pin.title.clear();
                }
                match error {
                    Failure::NotListed => Some(OpenError::Missing),
                    Failure::FoldersUnavailable => Some(OpenError::Unchecked),
                    Failure::Unavailable | Failure::RateLimited => Some(OpenError::Away),
                    _ => None,
                }
            }
        };
    }
    None
}

/// The server has said that the account does not get this title, also when the viewer has signed out
/// since: no place is saved for it then.
fn refuses(error: &Failure) -> bool {
    matches!(
        error,
        Failure::NotListed | Failure::Denied | Failure::AccountClosed
    )
}

/// The film did not open, but nobody said that the viewer may not see it. Its row keeps the title
/// it was shown with. After any other failure the title may be one that is hidden now.
fn says_nothing_of_access(error: &Failure) -> bool {
    matches!(
        error,
        Failure::Unavailable
            | Failure::InvalidReply
            | Failure::InvalidRange
            | Failure::RateLimited
            | Failure::NoDirectPlay
            | Failure::DiscImage
    )
}

fn reopen(location: &str) -> Result<Pending, Failure> {
    let mut ticket = ticket(location).ok_or(Failure::InvalidRequest)?;
    let server = ticket.server.upgrade().ok_or(Failure::Expired)?;
    ticket.open_error = None;
    ticket.pending_folders = None;
    let generation_changed = server
        .visibility()
        .is_ok_and(|policy| !policy.shows_all() && policy.folders().set() != ticket.verified_set);
    if ticket.state == State::Ready && hidden_since(&ticket) {
        return Err(Failure::NotListed);
    }
    if ticket.state != State::Ready || generation_changed {
        // The placeholder grants no access. Even after a successful retry,
        // prove membership and the exact edition again on the next open.
        if ticket.state == State::Restored {
            let mut map = registry();
            let entry = map.get_mut(location).ok_or(Failure::InvalidRequest)?;
            if entry.held || entry.policies != ticket.policies {
                return Err(Failure::InvalidRequest);
            }
            // Another opening may have been refused since `ticket`.
            let opened = entry.asked_again || entry.state != State::Unavailable;
            entry.withdraw();
            entry.asked_again = opened && !ticket.music;
        }
        let item = ticket.pin.item;
        let (row, verified_set) = if ticket.state == State::Ready {
            let mut checked = checked_rows(&server, &[item], Refused::Fails, CheckMode::Cached)?;
            if checked.unchecked.contains_key(&item) {
                return Err(Failure::FoldersUnavailable);
            }
            let set = checked.verified_sets.remove(&item).unwrap_or(0);
            (checked.rows.remove(&item).ok_or(Failure::NotListed)?, set)
        } else {
            visible_row_fresh(&server, item)?.ok_or(Failure::NotListed)?
        };
        let edition = listed_edition(Some(&row), &ticket.pin.edition)?;
        let found = resolve(Some(&row), edition)?.ok_or(Failure::NoDirectPlay)?;
        if ticket.scope.strong_count() == 0 || server.stopped() {
            return Err(Failure::InvalidRequest);
        }
        ticket.pin = Pin::new(item, edition, found.title);
        ticket.music = found.music;
        ticket.verified_set = verified_set;
        ticket.artwork = if found.music {
            None
        } else {
            video_artwork(Some(&row))
        };
    }
    let pin = &ticket.pin;
    let row = json!({"title":pin.title});
    let mut music = Music::default();
    let mut handoff = None;
    let reply = if ticket.music {
        music
            // No folder gave it out: the scope of its batch is the grant, below.
            .prepare(&server, Uuid::nil(), pin.item, &row, Some(&pin.edition))?
    } else {
        prepare(
            &server,
            &pin.item.simple().to_string(),
            &row,
            Wanted::Version(&pin.edition),
            ticket.chosen.as_ref().map(|chosen| &chosen.selection),
            &mut handoff,
            &mut Default::default(),
        )?
    };
    let mut entry = pending()
        .remove(reply["stream"].as_str().ok_or(Failure::InvalidReply)?)
        .ok_or(Failure::InvalidRequest)?;
    if entry.source.version != pin.edition || ticket.scope.strong_count() == 0 || server.stopped() {
        return Err(Failure::InvalidRequest);
    }
    if ticket.state != State::Ready {
        ticket.state = State::Restored;
    }
    if let Some(chosen) = &ticket.chosen {
        // The engine was told of the addresses and the file that were there first.
        if chosen.audio.len() == entry.audio.len() {
            entry.audio.clone_from(&chosen.audio);
        }
        entry.initial.chosen.clone_from(&chosen.initial.chosen);
    }
    if hidden_since(&ticket) {
        return Err(Failure::NotListed);
    }
    {
        let mut map = registry();
        let stored = map.get_mut(location).ok_or(Failure::InvalidRequest)?;
        if stored.held || stored.policies != ticket.policies {
            return Err(Failure::InvalidRequest);
        }
        *stored = ticket.clone();
    }
    entry.source.grant = if ticket.music {
        Grant::Music(ticket.scope)
    } else {
        Grant::SavedVideo(ticket.scope)
    };
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_has_the_file_of_its_own_edition() {
        let source =
            |id: &str| json!({"Id":id,"ETag":id,"Size":7,"RunTimeTicks":9,"MediaStreams":[]});
        let row = json!({"MediaSources":[source("one"), source("two")]});
        let name = |id: &str| same_file::SameFile::of(&source(id), true).name();
        let file = same_file(&row, "two").unwrap();
        assert!(file.has(&name("two")) && !file.has(&name("one")));
        assert_eq!(file.name(), name("two"));
        assert!(same_file(&row, "three").is_none());
    }
}
