//! A saved playlist owns identities, never live stream addresses. Only an
//! explicit Play resolves visible IDs. Reopen the exact original on each
//! decoder request, even after a pause, seek to another row, or repeat.
use super::*;
use crate::jellyfin::viewing::{PlaceOf, Places};
use crate::jellyfin::{Jellyfin, field, posters};
use crate::playlist_library::{PlaylistEntry, PlaylistSource};
use serde::Deserialize;
use std::collections::HashSet;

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
            edition: self.edition.clone(),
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

/// The IDs in a saved file are untrusted. Use the same authenticated batched
/// lookup and membership policy as History. Never follow a server-provided URL.
pub(super) fn visible_rows(server: &Server, ids: &[Uuid]) -> Result<HashMap<Uuid, Value>, Failure> {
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
                ("fields", "MediaSources,Genres,Tags,CustomRating"),
                ("collapseBoxSetItems", "false"),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let mut rows = reply["Items"]
            .as_array()
            .filter(|rows| rows.len() <= PAGE)
            .ok_or(Failure::InvalidReply)?
            .clone();
        policy.prepare(server, &rows)?;
        for mut row in rows.drain(..) {
            let id = Uuid::parse_str(field(&row, "Id")?).map_err(|_| Failure::InvalidReply)?;
            if !chunk.contains(&id) || row["IsFolder"] == true {
                return Err(Failure::Denied);
            }
            if !policy.permits(&row) {
                // A closed library hides this occurrence, never the other pins.
                // Explicit local content filters still reject a forged playlist.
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

/// [`visible_rows`] without the titles that the server has no more. A closed one reads the same.
fn listed_rows(server: &Server, ids: &[Uuid]) -> Result<HashMap<Uuid, Value>, Failure> {
    let mut rows = visible_rows(server, ids).map_err(|error| match error {
        Failure::Denied => Failure::NotListed,
        other => other,
    })?;
    let missing = server
        .visibility()?
        .confirm_titles(server, rows.keys().copied())?;
    rows.retain(|id, _| !missing.contains(id));
    Ok(rows)
}

/// Whether the content policy in force lets the account see `item`.
pub(in crate::jellyfin) fn allows(server: &Server, item: Uuid) -> Result<bool, Failure> {
    match visible_rows(server, &[item]) {
        Ok(rows) => Ok(rows.contains_key(&item)),
        Err(Failure::Denied) => Ok(false),
        Err(error) => Err(error),
    }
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
        let rows = visible_rows(server, &album.tracks)?;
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
        for location in streams {
            let pin = client
                .handoff
                .as_ref()
                .filter(|active| active.0 == location)
                .and_then(|active| active.1.clone())
                .or_else(|| {
                    let ticket =
                        ticket(&location).filter(|t| t.server.ptr_eq(&Arc::downgrade(server)))?;
                    let mut pin = ticket.pin;
                    if ticket.state == State::Unavailable {
                        // On the screen it stays. Nobody has proved that it may go to the disk.
                        pin.title.clear();
                    }
                    Some(pin)
                });
            let pin = match pin {
                Some(pin) => pin,
                None => unauthorized(&location, profile)?,
            };
            entries.push(pin.entry(profile)?);
        }
        for entry in client.queue.entries() {
            let item = Uuid::parse_str(&entry.id).map_err(|_| Failure::InvalidRequest)?;
            entries
                .push(Pin::new(item, &entry.version, field(&entry.row, "title")?).entry(profile)?);
        }
    }
    Ok(json!({"playlistEntries":entries}))
}

/// References to videos picked in a list, whatever plays now. A title without
/// exactly one playable file is left out: nothing here chooses an edition for
/// the viewer. The shell compares the counts and says how many are missing.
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
    let rows = visible_rows(server, &videos)?;
    let mut entries = Vec::new();
    for item in videos {
        let Some(row) = rows.get(&item) else { continue };
        let Ok([original]) = versions(row) else {
            continue;
        };
        let Some(edition) = file_source_id(original) else {
            continue;
        };
        // The same check as when the playlist opens, so that one title which
        // cannot play never closes the whole playlist.
        if let Ok(Some(video)) = resolve(Some(row), edition)
            && !video.music
        {
            entries.push(Pin::new(item, edition, video.title).entry(profile)?);
        }
    }
    Ok(json!({"playlistEntries":entries}))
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
}

#[derive(Clone)]
struct Ticket {
    profile: String,
    pin: Pin,
    artwork: Option<Arc<Value>>,
    music: bool,
    state: State,
    open_error: Option<OpenError>,
    /// Who has the place in this film, as the list of the server described its file.
    place: Option<PlaceOf>,
    /// The tracks that were chosen on the page of the film. They are kept here and written nowhere.
    chosen: Option<Chosen>,
    /// The viewer added it with Play Next.
    added: bool,
    /// A new content policy has not looked at it yet. Until then it is nobody's row.
    held: bool,
    server: Weak<Server>,
    scope: Weak<()>,
}

#[derive(Clone)]
struct Chosen {
    selection: options::Selection,
    /// A subtitle file that it names lives as long as this.
    initial: Arc<options::Initial>,
}

fn registry() -> MutexGuard<'static, HashMap<String, Ticket>> {
    static MAP: LazyLock<Mutex<HashMap<String, Ticket>>> = LazyLock::new(Mutex::default);
    MAP.lock().unwrap_or_else(PoisonError::into_inner)
}

fn ticket(location: &str) -> Option<Ticket> {
    let ticket = registry().get(location).cloned()?;
    let lives = !ticket.held && ticket.scope.strong_count() > 0;
    (lives && !ticket.server.upgrade()?.stopped()).then_some(ticket)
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
/// takes the place of the one it stands in does not take it away (#1827).
pub fn added_film(location: &str) -> Option<String> {
    let entry = ticket(location).filter(|entry| entry.added)?;
    Some(entry.pin.item.simple().to_string())
}

/// Only the account schedule stops automatic advance through a saved queue.
pub fn saved_account_closed(location: &str) -> bool {
    ticket(location).is_some_and(|entry| matches!(entry.open_error, Some(OpenError::Closed)))
}

/// Why a row that is unavailable did not open, in few words. A title that is gone, one in a library
/// that is closed to the account and one that the content policy hides read the same. So does a
/// sign-in that has ended: the server answers 401 for a closed library as well (#1822).
pub fn unavailable_reason(location: &str) -> &'static str {
    match ticket(location).and_then(|entry| entry.open_error) {
        Some(OpenError::Away) => "Jellyfin server unavailable",
        _ => "Jellyfin item unavailable",
    }
}

/// The card of a row whose server is away. Kept apart from [`saved_open_failure`]: nobody has
/// refused the title, so the queue does not go on past it.
pub fn server_unavailable(
    location: &str,
) -> Option<crate::playback_failure::PlaybackFailureDiagnostic> {
    let away = matches!(ticket(location)?.open_error, Some(OpenError::Away));
    let message = "The Jellyfin server is unavailable. You can retry or choose another.";
    away.then(|| crate::playback_failure::PlaybackFailureDiagnostic {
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
            OpenError::Away => return None,
        },
        // A film of the library that has been open before.
        None => super::again::refusal(location)?,
    };
    Some(PlaybackFailureDiagnostic {
        message: reason.into(),
        ..PlaybackFailureDiagnostic::application(reason)
    })
}

pub(super) fn title(location: &str) -> Option<String> {
    ticket(location)
        .filter(|entry| entry.state != State::Unavailable)
        .map(|entry| entry.pin.title)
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
        .map(|entry| entry.pin.title)
        .filter(|title| !title.is_empty())
}

/// None for a row of a private session too, which has no profile: nothing of it is written down.
pub(super) fn resume_pin(location: &str) -> Option<(String, Uuid, String)> {
    let entry = ticket(location).filter(|entry| !entry.profile.is_empty())?;
    Some((entry.profile, entry.pin.item, entry.pin.edition))
}

/// How the engine loads a row whose tracks were chosen on the page of the film.
pub(super) fn chosen_tracks(location: &str) -> Option<Vec<(&'static str, String)>> {
    let chosen = ticket(location)?.chosen?;
    Some(chosen.initial.options.clone())
}

pub(in crate::jellyfin) fn is_music(location: &str) -> bool {
    ticket(location).is_some_and(|entry| entry.music)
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
    if music && versions.len() > 1 {
        return Err(Failure::NoDirectPlay);
    }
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

impl Batch {
    /// A row for each pin, and how many of them are discs. What `rows` does not list has a row that
    /// opens nothing.
    fn of(
        server: &Arc<Server>,
        owner: &Owner<'_>,
        rows: &HashMap<Uuid, Value>,
        pins: Vec<(Uuid, &String)>,
    ) -> Result<(Self, usize), Failure> {
        let mut batch = Self {
            id: Uuid::new_v4(),
            scope: Arc::new(()),
            streams: Vec::new(),
        };
        let mut artwork = HashMap::new();
        let mut discs = 0;
        for (item, edition) in pins {
            let found = match resolve(rows.get(&item), edition) {
                // Automatic advance skips a disc; the other rows still play.
                Err(Failure::DiscImage) => {
                    discs += 1;
                    None
                }
                other => other?,
            };
            let (title, music, suffix, state) = match found {
                Some(m) => (m.title, m.music, m.suffix, State::Ready),
                None => ("", false, "Unavailable".to_owned(), State::Unavailable),
            };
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
                open_error: None,
                place: if state == State::Ready && !music {
                    rows.get(&item)
                        .and_then(|row| same_file(row, edition))
                        .zip(owner.places)
                        .map(|(file, places)| places.place_of(item, file))
                } else {
                    None
                },
                chosen: None,
                added: false,
                held: false,
                server: Arc::downgrade(server),
                scope: Arc::downgrade(&batch.scope),
            };
            registry().insert(location.clone(), ticket);
            if owner.places.is_some() {
                crate::jellyfin::films::given_out(&location, owner.account, item);
            }
            batch.streams.push(location);
        }
        Ok((batch, discs))
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let mut map = registry();
        for location in &self.streams {
            map.remove(location);
        }
    }
}

/// Keep the playing batch valid until the session accepts a replacement.
/// Sign-out, visibility and private-mode transitions discard both batches.
#[derive(Default)]
pub(in crate::jellyfin) struct Playlists {
    current: Option<Batch>,
    staged: Option<Batch>,
    /// The films of Play Next (#1827), each a batch of one row. A replacement of the queue does not
    /// take them back: the ones that still wait follow it.
    added: Vec<Batch>,
}

/// What a row of a film is made of, beside the film.
struct Owner<'a> {
    /// Empty for a row that must not be written down.
    profile: &'a str,
    account: &'a str,
    /// None keeps no place in the film.
    places: Option<&'a Places>,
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
        if self.added.len() >= MAX_ENTRIES {
            return Err(Failure::InvalidRequest);
        }
        let rows = listed_rows(server, &[item])?;
        let edition = match version {
            Some(version) => version,
            None => field(&options::only_edition(server, item)?, "id")?.to_owned(),
        };
        let video = resolve(rows.get(&item), &edition)?;
        if rows.is_empty() {
            return Err(Failure::NotListed);
        }
        if video.is_none_or(|video| video.music) {
            return Err(Failure::NoDirectPlay);
        }
        let chosen = selection
            .map(|selection| {
                let initial = options::chosen(server, item, &edition, &selection)?;
                Ok(Chosen {
                    selection,
                    initial: Arc::new(initial),
                })
            })
            .transpose()?;
        let owner = Owner {
            profile: profile.unwrap_or_default(),
            account,
            places: profile.map(|_| places),
        };
        let (batch, _) = Batch::of(server, &owner, &rows, vec![(item, &edition)])?;
        let stream = batch.streams[0].clone();
        if let Some(ticket) = registry().get_mut(&stream) {
            ticket.chosen = chosen;
            ticket.added = true;
        }
        self.added.push(batch);
        Ok(json!({"queueStream":stream}))
    }

    /// A new content policy comes. Only the films of Play Next go through it, and none of them is
    /// anybody's row before [`Self::recheck`] has seen it.
    pub(in crate::jellyfin) fn hold_added(&mut self) {
        let added = std::mem::take(&mut self.added);
        *self = Self {
            added,
            ..Self::default()
        };
        let mut map = registry();
        for location in self.added.iter().flat_map(|batch| &batch.streams) {
            if let Some(ticket) = map.get_mut(location) {
                ticket.held = true;
            }
        }
    }

    /// The policy in force allows a film, or its row says nothing about what it was. An error leaves
    /// them held for the next policy.
    pub(in crate::jellyfin) fn recheck(
        &mut self,
        server: &Arc<Server>,
        profile: Option<&str>,
    ) -> Result<(), Failure> {
        for location in self.added.iter().flat_map(|batch| &batch.streams) {
            let Some(item) = registry().get(location).map(|entry| entry.pin.item) else {
                continue;
            };
            let found = match listed_rows(server, &[item]) {
                Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
                other => other,
            };
            let mut map = registry();
            let Some(ticket) = map.get_mut(location) else {
                continue;
            };
            ticket.held = false;
            ticket.profile = profile.unwrap_or_default().to_owned();
            let row = found.as_ref().ok().and_then(|rows| rows.get(&item));
            if row.is_some() {
                ticket.artwork = video_artwork(row);
                continue;
            }
            ticket.withdraw();
            ticket.pin.title.clear();
            ticket.open_error = matches!(found, Err(Failure::Unavailable | Failure::RateLimited))
                .then_some(OpenError::Away);
        }
        Ok(())
    }

    pub(in crate::jellyfin) fn prepare(
        &mut self,
        server: &Arc<Server>,
        places: &Places,
        account: &str,
        profile: &str,
        sources: Vec<PlaylistSource>,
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
            if owner != profile || !source.valid() {
                return Err(Failure::InvalidRequest);
            }
            pins.push((*item, edition));
        }
        let ids = pins.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let rows = listed_rows(server, &ids)?;
        let owner = Owner {
            profile,
            account,
            places: Some(places),
        };
        let (batch, discs) = Batch::of(server, &owner, &rows, pins)?;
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
        let rows = visible_rows(server, videos)?;
        let mut seen = HashSet::new();
        let mut index = None;
        let mut sources = Vec::new();
        for item in videos.iter().copied().filter(|item| seen.insert(*item)) {
            let row = rows.get(&item);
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
        let mut reply = self.prepare(server, places, account, profile, sources)?;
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
        let mut batches = self.current.iter().chain(&self.added);
        let batch = batches.find(|batch| entry.scope.ptr_eq(&Arc::downgrade(&batch.scope)))?;
        let (reader, item) = subtitles::subtitle_source(location)?;
        if !entry.scope.ptr_eq(&Arc::downgrade(&batch.scope))
            || !entry.server.ptr_eq(&Arc::downgrade(server))
            || !Arc::ptr_eq(&reader, server)
            || item != entry.pin.item
            || entry.music
            || entry.state == State::Unavailable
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
        self.current = self.staged.take();
        Ok(json!({}))
    }
}

impl Ticket {
    /// Keep the row and its exact pin, but grant nothing until an explicit Retry
    /// proves membership and the edition again.
    fn withdraw(&mut self) {
        self.state = State::Unavailable;
        self.artwork = None;
        self.music = false;
    }
}

/// The film of a saved row that `server` opened, or will open.
fn film(server: &Arc<Server>, stream: &str) -> Option<Ticket> {
    ticket(stream).filter(|entry| {
        !entry.music
            && entry.state != State::Unavailable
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
    follow_edition(
        server,
        viewing,
        stream,
        ticket.pin.item,
        &ticket.pin.edition,
        &json!({}),
    )
}

/// Keep the places of `stream`, which is this edition of `item`. `row`: what is known of it.
pub(super) fn follow_edition(
    server: &Arc<Server>,
    viewing: &mut crate::jellyfin::viewing::Viewing,
    stream: &str,
    item: Uuid,
    edition: &str,
    row: &Value,
) -> Result<(), Failure> {
    let info = server.playback_info(item)?;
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
    let error = match reopen(location) {
        Ok(entry) => return Some(entry),
        Err(error) => error,
    };
    // A row that a new policy has not looked at yet keeps what it is until then.
    if let Some(entry) = registry().get_mut(location).filter(|entry| !entry.held) {
        entry.open_error = match error {
            Failure::AccountClosed => Some(OpenError::Closed),
            _ => {
                entry.withdraw();
                if !says_nothing_of_access(&error) {
                    entry.pin.title.clear();
                }
                match error {
                    Failure::NotListed => Some(OpenError::Missing),
                    Failure::Unavailable | Failure::RateLimited => Some(OpenError::Away),
                    _ => None,
                }
            }
        };
    }
    None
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
    if ticket.state != State::Ready {
        // The placeholder grants no access. Even after a successful retry,
        // prove membership and the exact edition again on the next open.
        if ticket.state == State::Restored {
            registry()
                .get_mut(location)
                .ok_or(Failure::InvalidRequest)?
                .withdraw();
        }
        let item = ticket.pin.item;
        let rows = visible_rows(&server, &[item])?;
        let row = rows.get(&item).ok_or(Failure::NotListed)?;
        let found = resolve(Some(row), &ticket.pin.edition)?.ok_or(Failure::NoDirectPlay)?;
        if ticket.scope.strong_count() == 0 || server.stopped() {
            return Err(Failure::InvalidRequest);
        }
        ticket.pin = Pin::new(item, &ticket.pin.edition, found.title);
        ticket.music = found.music;
        ticket.artwork = if found.music {
            None
        } else {
            video_artwork(rows.get(&item))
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
    *registry()
        .get_mut(location)
        .ok_or(Failure::InvalidRequest)? = ticket.clone();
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
