//! One-shot, in-process handoff to libmpv's read-only stream API. No local
//! listener, cookies, persistent URL or globally configured HTTP headers.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use ureq::http::HeaderValue;
use uuid::Uuid;

pub(super) mod again;
pub(super) mod audio;
mod held;
mod music;
pub(super) mod options;
pub(super) mod same_file;
pub(super) mod saved;
mod still;
pub use again::{chosen_in_private, opens_again, played, private_session_over, starts_over};
pub use audio::{AudioChoice, audio_choices, is_sidecar_choice};
pub(super) use held::Held;
pub use held::hold_break;
pub(super) use music::Music;
pub(super) use still::still;
mod clip;
use super::focus::FocusLease;
use super::intro::IntroLease;
use super::server::{Failure, MediaRoute, RangeBudget, Server};
use super::subtitles::{self, SubtitleLease};
use super::trickplay::PreviewLease;
pub use clip::{ClipSource, StagedClip};

const BLOCK: u64 = 1024 * 1024;
const STREAM_RANGE: u64 = 16 * BLOCK;
const STREAM_CHUNK: u64 = BLOCK / 8;
const MAX_BLOCKS: usize = (32 * BLOCK / STREAM_CHUNK) as usize;
const LIFETIME: Duration = Duration::from_secs(60);
const PREFIX: &str = "okpjellyfin://";

/// This protocol can never be restored from history, even within one launch.
pub fn is_direct_play(location: &str) -> bool {
    location.starts_with(PREFIX)
}

#[derive(Clone)]
enum Grant {
    Video,
    SavedVideo(Weak<()>),
    Sidecar(audio::AudioRange),
    Music(Weak<()>),
}

impl Grant {
    fn active(&self) -> bool {
        match self {
            Self::Video => true,
            Self::Sidecar(audio) => audio.active(),
            Self::Music(scope) | Self::SavedVideo(scope) => scope.strong_count() != 0,
        }
    }

    fn route(&self) -> MediaRoute {
        match self {
            Self::Video | Self::SavedVideo(_) => MediaRoute::Video,
            Self::Sidecar(audio) => MediaRoute::Sidecar(audio.index),
            Self::Music(_) => MediaRoute::Music,
        }
    }
}

#[derive(Clone)]
struct Original {
    grant: Grant,
    item: Uuid,
    version: String,
    item_chapters: bool,
    embedded_audio: bool,
    length: u64,
    validator: Option<HeaderValue>,
    server: Weak<Server>,
}

impl Original {
    fn range(
        &mut self,
        server: &Server,
        offset: u64,
        last: u64,
    ) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        self.read_range(server, offset, last, RangeBudget::Standard)
    }

    fn read_range(
        &mut self,
        server: &Server,
        offset: u64,
        last: u64,
        budget: RangeBudget,
    ) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        if offset > last || last >= self.length {
            return Err(Failure::InvalidRange);
        }
        let reply = server.fetch_range(
            self.item,
            &self.version,
            self.grant.route(),
            offset..=last,
            // A weak tag can indicate a change but is invalid in If-Range.
            self.validator.as_ref().filter(|tag| strong_etag(tag)),
            budget,
        )?;
        if content_length(&reply, offset, last)? != self.length
            || !valid_body_length(&reply, last + 1 - offset)
        {
            return Err(Failure::InvalidRange);
        }
        if let Some(current) = reply.headers().get("ETag") {
            if self.validator.as_ref().is_some_and(|tag| tag != current) {
                return Err(Failure::InvalidRange);
            }
            self.validator.get_or_insert_with(|| current.clone());
        }
        Ok(reply)
    }
}

pub fn initial_tracks(location: &str) -> Vec<(&'static str, String)> {
    if saved::is_music(location) || music::song(location).is_some() {
        return vec![("vid", "no".into())];
    }
    let waiting = pending()
        .get(location)
        .map(|entry| entry.initial.options.clone());
    waiting
        .or_else(|| saved::chosen_tracks(location))
        .unwrap_or_default()
}

/// Load options on the engine's pre-load worker. A pending page choice may
/// require a Jellyfin request before the decoder can use it.
pub fn load_options(location: &str, start: Option<f64>) -> Vec<(&'static str, String)> {
    saved::retry_row_tracks(location, || false);
    cached_load_options(location, start)
}

/// Resolve playlist track choices with one deadline for all Jellyfin requests.
pub fn retry_load_options(
    location: &str,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> Vec<(&'static str, String)> {
    super::in_turn(deadline.saturating_duration_since(Instant::now()), || {
        saved::retry_row_tracks(location, || cancelled() || super::turn_is_over());
    });
    cached_load_options(location, None)
}

/// How the shell opens `location` at `start`, using only the options already available.
pub fn cached_load_options(location: &str, start: Option<f64>) -> Vec<(&'static str, String)> {
    let mut options = if pending().contains_key(location) {
        initial_tracks(location)
    } else {
        let mut options = initial_tracks(location);
        options.extend(again::options(location));
        options
    };
    if let Some(at) = again::start(location, start) {
        options.push(("start", format!("{at:.3}")));
    }
    options
}

/// Whether [`cached_load_options`] says which subtitles `location` begins with, or that it has none: they
/// were chosen on the page of the film, or were on when it was open before. To be asked before it.
#[must_use]
pub fn names_subtitles(location: &str) -> bool {
    let of_page = pending().get(location).map(|entry| {
        let mut options = entry.initial.options.iter();
        options.any(|(name, _)| *name == "sid")
    });
    of_page.unwrap_or_else(|| again::names_subtitles(location))
}

struct Pending {
    /// Set when it may open again later.
    leave: Option<again::Leave>,
    initial: options::Initial,
    verified_scenes: bool,
    first_range: Option<Vec<u8>>,
    audio: Vec<AudioChoice>,
    source: Original,
    subtitles: subtitles::Listed,
    title: String,
    created: Instant,
}

type PendingMap = HashMap<String, Pending>;

fn pending() -> MutexGuard<'static, PendingMap> {
    static PENDING: LazyLock<Mutex<PendingMap>> = LazyLock::new(Mutex::default);
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Release an unused one-shot album grant without affecting a playing reader.
pub fn discard_music_stream(location: &str) {
    let mut grants = pending();
    if grants
        .get(location)
        .is_some_and(|item| matches!(item.source.grant, Grant::Music(_)))
    {
        grants.remove(location);
    }
}

#[derive(Clone)]
struct HandoffPin {
    profile: String,
    item: Uuid,
    edition: String,
    server: Weak<Server>,
}

fn handoff_pins() -> MutexGuard<'static, HashMap<String, HandoffPin>> {
    static PINS: LazyLock<Mutex<HashMap<String, HandoffPin>>> = LazyLock::new(Mutex::default);
    PINS.lock().unwrap_or_else(PoisonError::into_inner)
}

// Album browsing gives item IDs, not editions. The colon cannot occur in a
// media source ID. Keep the Audio constraint even after learning the file ID.
const ALBUM_ORIGINAL: &str = "audio:original";
const ALBUM_FILE: &str = "audio:file:";

pub(crate) fn album_edition(edition: &str) -> bool {
    edition == ALBUM_ORIGINAL
        || edition
            .strip_prefix(ALBUM_FILE)
            .is_some_and(valid_media_source_id)
}

type ResumeRef = (String, Uuid, String);

fn resume_placeholders() -> MutexGuard<'static, HashMap<String, ResumeRef>> {
    static ROWS: LazyLock<Mutex<HashMap<String, ResumeRef>>> = LazyLock::new(Mutex::default);
    ROWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A stand-in for a restored queue row that could not be re-authorized
/// (no client yet, signed out, or another profile). It grants and opens
/// nothing, reads as unavailable, and keeps only the credential-free
/// reference so the next normal quit persists the row again.
pub(crate) fn resume_placeholder(profile: &str, item: Uuid, edition: &str) -> String {
    let location = format!("{PREFIX}{}/Unavailable", Uuid::new_v4().simple());
    resume_placeholders().insert(
        location.clone(),
        (profile.to_owned(), item, edition.to_owned()),
    );
    location
}

/// Whether `location` is such a stand-in: its row waits for its account or server.
pub fn is_resume_placeholder(location: &str) -> bool {
    is_direct_play(location) && resume_placeholders().contains_key(location)
}

/// Whether `location` was given for one opening that has not happened yet. A new content policy
/// takes it back. After a minute it opens nothing any more, so nobody waits longer for it.
pub fn awaits_opening(location: &str) -> bool {
    pending()
        .get(location)
        .is_some_and(|entry| entry.created.elapsed() <= LIFETIME)
}

/// Whether `location` is a song of the library, and not a film.
pub fn is_song(location: &str) -> bool {
    is_direct_play(location) && (location.contains("/Music.") || saved::is_music(location))
}

/// A queued song of the library whose address a content policy or a sign-out has withdrawn.
pub fn is_withdrawn_song(location: &str) -> bool {
    is_direct_play(location)
        && location.ends_with("/Music.audio")
        && music::song(location).is_none_or(|song| song.is_left())
}

/// Whether a film goes on when the client applies a new content policy: the decoder has it, and
/// its address was given for one opening, or by Play Next. The policy withdraws a song and a saved row.
pub fn outlives_policy(location: &str) -> bool {
    if saved::added_row_lives(location) {
        return true;
    }
    is_direct_play(location)
        && !saved::is_saved_playlist_stream(location)
        && !is_resume_placeholder(location)
        && !location.contains("/Music.")
}

/// Credential-free `(profile, item, edition)` reference for a live,
/// non-private `okpjellyfin://` stream in this process.
pub fn resume_pin(location: &str) -> Option<(String, Uuid, String)> {
    if !is_direct_play(location) {
        return None;
    }
    if let Some(pin) = saved::resume_pin(location).or_else(|| music::resume_pin(location)) {
        return Some(pin);
    }
    if let Some(pin) = resume_placeholders().get(location) {
        return Some(pin.clone());
    }
    let pin = handoff_pins().get(location)?.clone();
    (!pin.server.upgrade()?.stopped()).then_some((pin.profile, pin.item, pin.edition))
}

/// A client owns one unclaimed video handoff and up to two for music.
/// Once opened, libmpv owns the reader until close.
pub(super) struct Handoff(String, Option<saved::Pin>);

impl Drop for Handoff {
    fn drop(&mut self) {
        pending().remove(&self.0);
        handoff_pins().remove(&self.0);
    }
}

pub fn direct_play_title(location: &str) -> Option<String> {
    if !is_direct_play(location) {
        return None;
    }
    music::song(location)
        .map(|song| song.title)
        .or_else(|| saved::title(location))
        .or_else(|| pending().get(location).map(|entry| entry.title.clone()))
}

pub fn queued_music_track(location: &str) -> Option<String> {
    Some(music::song(location)?.item.simple().to_string())
}

pub fn queued_music_album(location: &str) -> Option<String> {
    Some(music::song(location)?.album.simple().to_string())
}

pub(super) fn has_pending_preview(location: &str) -> bool {
    pending().get(location).is_some_and(|entry| {
        entry.created.elapsed() <= LIFETIME
            && matches!(entry.source.grant, Grant::Video)
            && Uuid::parse_str(&entry.source.version).is_ok()
            && entry.source.server.upgrade().is_some_and(|s| !s.stopped())
    })
}

struct Version<'a> {
    id: &'a str,
    streams: &'a Value,
    container: String,
    description: String,
}

// Jellyfin can expose the FFmpeg demuxer's comma-separated aliases rather
// than a file extension. Only map known families to a decoder hint. Never
// put an arbitrary server value or path in the handoff URI.
pub(super) fn canonical_container(raw: &str) -> Option<String> {
    if raw.len() > 128 {
        return None;
    }
    let name = raw.trim().to_ascii_lowercase();
    let family = |allowed: &[&str]| name.split(',').all(|part| allowed.contains(&part.trim()));
    match name.as_str() {
        "mkv" | "mp4" | "webm" | "m4v" | "mov" | "avi" | "mpeg" | "mpg" | "ts" | "m2ts" | "wmv"
        | "flv" | "ogv" | "wav" => Some(name),
        "mpegts" => Some("ts".into()),
        "matroska" => Some("mkv".into()),
        _ if name.contains(',') && family(&["matroska", "mkv", "webm"]) => Some("mkv".into()),
        _ if name.split(',').any(|part| part.trim() == "mp4")
            && family(&["mov", "mp4", "m4a", "3gp", "3g2", "mj2", "m4v"]) =>
        {
            Some("mp4".into())
        }
        _ => None,
    }
}

/// A disc image or a disc folder. The server offers an image for Direct Play
/// like any file, and `Container` can name the format probed inside it, so
/// only `VideoType` is reliable. Servers may leave it out for ordinary files.
fn is_disc(source: &Value) -> bool {
    let one_of = |value: &Value, names: &[&str]| {
        value
            .as_str()
            .is_some_and(|text| names.iter().any(|name| text.eq_ignore_ascii_case(name)))
    };
    let kind = &source["VideoType"];
    one_of(kind, &["Iso", "Dvd", "BluRay"])
        || one_of(&source["Container"], &["iso"])
        || !one_of(kind, &["VideoFile"]) && one_of(&source["IsoType"], &["Dvd", "BluRay"])
}

/// Discs beside a single file leave nothing to choose.
fn one_file(sources: &[Value]) -> bool {
    sources.iter().filter(|source| !is_disc(source)).count() == 1
}

/// Why none of these sources can be played.
fn refusal<'a>(sources: impl IntoIterator<Item = &'a Value>) -> Failure {
    if sources.into_iter().any(is_disc) {
        Failure::DiscImage
    } else {
        Failure::NoDirectPlay
    }
}

pub(super) fn eligible(source: &Value) -> bool {
    version(source).is_some()
}

fn direct_source_id(source: &Value) -> Option<&str> {
    if source["SupportsDirectPlay"] != true {
        return None;
    }
    file_source_id(source)
}

pub(super) fn file_source_id(source: &Value) -> Option<&str> {
    if source["Protocol"] != "File"
        || [
            "IsRemote",
            "IsInfiniteStream",
            "RequiresOpening",
            "RequiresClosing",
        ]
        .iter()
        .any(|key| source[*key] == true)
    {
        return None;
    }
    let id = source["Id"].as_str()?;
    valid_media_source_id(id).then_some(id)
}

pub(crate) fn valid_media_source_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn version(source: &Value) -> Option<Version<'_>> {
    if is_disc(source) {
        return None;
    }
    let id = direct_source_id(source)?;
    let container = canonical_container(source["Container"].as_str()?)?;
    let mut description = container.to_ascii_uppercase();
    if let Some(height) = source["MediaStreams"]
        .as_array()
        .and_then(|streams| streams.iter().find(|s| s["Type"] == "Video")?["Height"].as_u64())
    {
        description.push_str(&format!(" · {height}p"));
    }
    if let Some(ticks) = source["RunTimeTicks"].as_u64() {
        let sec = ticks / 10_000_000;
        description.push_str(&format!(
            " · {}:{:02}:{:02}",
            sec / 3600,
            sec / 60 % 60,
            sec % 60
        ));
    }
    if let Some(bytes) = source["Size"].as_u64() {
        description.push_str(&format!(" · {:.2} GB", bytes as f64 / 1e9));
    }
    Some(Version {
        id,
        streams: &source["MediaStreams"],
        container,
        description,
    })
}

/// The edition a play request asks for.
#[derive(Clone, Copy)]
pub(super) enum Wanted<'a> {
    /// The only one there is, or a list to choose from.
    Any,
    Version(&'a str),
    /// The one a place was kept in, by its revision. When the server no longer
    /// has it, this is the same as `Any`.
    Kept(&'a str),
}

pub(super) fn prepare(
    server: &Arc<Server>,
    id: &str,
    row: &Value,
    wanted: Wanted<'_>,
    selection: Option<&options::Selection>,
    handoff: &mut Option<Handoff>,
    viewing: &mut super::viewing::Viewing,
) -> Result<Value, Failure> {
    let title = super::field(row, "title")?;
    let item = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
    let info = server.playback_info(item)?;
    let sources = info["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    let versions: Vec<_> = sources.iter().filter_map(version).collect();
    if versions.is_empty() {
        return Err(refusal(sources));
    }
    // UserData is item-wide. Never assume the same timeline across editions.
    let multiple = sources.len() > 1;
    let kept = match wanted {
        Wanted::Kept(edition) => sources
            .iter()
            .filter(|source| same_file::SameFile::of(source, multiple).has(edition))
            .find_map(|source| versions.iter().find(|v| source["Id"] == v.id))
            .map(|v| v.id),
        _ => None,
    };
    let choice = match wanted {
        Wanted::Version(id) => Some(id),
        _ => kept,
    };
    let selected = match choice {
        Some(id) => versions
            .iter()
            .find(|v| v.id == id)
            .ok_or_else(|| refusal(sources.iter().filter(|s| s["Id"] == id)))?,
        None if multiple && !one_file(sources) => {
            let choices: Vec<_> = versions
                .iter()
                .map(|v| json!({"id":v.id,"label":v.description}))
                .collect();
            return Ok(json!({"versions":choices}));
        }
        None => &versions[0],
    };
    let audio = audio::choices(selected.streams);
    let mut subs = subtitles::Listed::of(selected.streams);
    let selected_source = sources
        .iter()
        .find(|s| s["Id"] == selected.id)
        .ok_or(Failure::InvalidReply)?;
    let initial = if let Some(settings) = selection {
        options::resolve(server, item, selected_source, multiple, settings, &audio)?
    } else {
        options::Initial::default()
    };
    let page = initial.page.as_ref().map(|page| page.index);
    subs.beside.retain(|s| Some(s.index) != page);
    // Ask for the decoder's first range when the server advertises a film-sized
    // file. Content-Range still determines the actual length. Without a size
    // hint keep the single-byte probe.
    let requested = if selected_source["Size"]
        .as_u64()
        .is_some_and(|size| size >= BLOCK)
    {
        BLOCK
    } else {
        1
    };
    let probe = server.video(item, selected.id, 0, requested - 1, None)?;
    let (end, length) = opening_range(&probe, requested)?;
    let validator = probe.headers().get("ETag").cloned();
    // Finish the response here. An unclaimed handoff can outlive the
    // page that requested it, so it must not own a live response body.
    let prefix = read_body(probe, end)?;
    let first_range = (end > 1).then_some(prefix);
    let mut source = Original {
        grant: Grant::Video,
        server: Arc::downgrade(server),
        item,
        version: selected.id.to_owned(),
        // Item-level chapters describe the main cut. For a single source the
        // playback ID need not be the item's UUID.
        item_chapters: !multiple || Uuid::parse_str(selected.id).ok() == Some(item),
        embedded_audio: selected.streams.as_array().is_some_and(|streams| {
            streams
                .iter()
                .any(|stream| stream["Type"] == "Audio" && stream["IsExternal"] != true)
        }),
        length,
        validator,
    };
    let verified_scenes = super::scenes::matches(length, |offset, len| {
        if offset == 0
            && let Some(prefix) = first_range
                .as_deref()
                .and_then(|bytes| bytes.get(..len as usize))
        {
            return Some(prefix.to_vec());
        }
        let response = source.range(server, offset, offset + len - 1).ok()?;
        read_body(response, len).ok()
    });
    let location = format!(
        "{PREFIX}{}/Jellyfin.{}",
        Uuid::new_v4().simple(),
        selected.container
    );
    let mut reply = json!({"stream":location, "canResume":!multiple && (choice.is_none() || selection.is_some())});
    if let Some(id) = kept {
        reply["version"] = id.into();
    }
    let original = super::viewing::Original {
        item,
        row,
        multiple,
        length,
        source: selected_source,
    };
    viewing.open(server, original, &mut reply)?;
    pending().insert(
        location.clone(),
        Pending {
            leave: None,
            verified_scenes,
            first_range,
            source,
            subtitles: subs,
            audio,
            initial,
            title: title
                .chars()
                .filter(|c| !c.is_control())
                .take(300)
                .collect(),
            created: Instant::now(),
        },
    );
    if let Ok(policy) = server.visibility()
        && let Some(profile) = viewing.playlist_profile(&policy)
    {
        handoff_pins().insert(
            location.clone(),
            HandoffPin {
                profile,
                item,
                edition: selected.id.to_owned(),
                server: Arc::downgrade(server),
            },
        );
    }
    *handoff = Some(Handoff(
        location,
        (!viewing.private).then(|| saved::Pin::new(item, selected.id, title)),
    ));
    Ok(reply)
}

/// The opening response may be shorter than requested, including at EOF.
fn opening_range(
    response: &ureq::http::Response<ureq::Body>,
    requested: u64,
) -> Result<(u64, u64), Failure> {
    let (last, _) = response
        .headers()
        .get("Content-Range")
        .and_then(|value| value.to_str().ok())
        .and_then(|range| range.strip_prefix("bytes 0-")?.split_once('/'))
        .ok_or(Failure::InvalidRange)?;
    let last = last
        .parse::<u64>()
        .ok()
        .filter(|last| *last < requested)
        .ok_or(Failure::InvalidRange)?;
    let length = content_length(response, 0, last)?;
    let end = last + 1;
    if response
        .headers()
        .get("Content-Length")
        .is_some_and(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()) != Some(end))
    {
        return Err(Failure::InvalidRange);
    }
    Ok((end, length))
}

pub(super) fn content_length(
    response: &ureq::http::Response<ureq::Body>,
    first: u64,
    last: u64,
) -> Result<u64, Failure> {
    let (span, length) = content_range(response)?;
    let expected = format!("bytes {first}-{last}");
    if span != expected || length <= last {
        return Err(Failure::InvalidRange);
    }
    Ok(length)
}

fn content_range(response: &ureq::http::Response<ureq::Body>) -> Result<(&str, u64), Failure> {
    let (span, total) = response
        .headers()
        .get("Content-Range")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once('/'))
        .ok_or(Failure::InvalidRange)?;
    let total = total
        .parse::<u64>()
        .ok()
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or(Failure::InvalidRange)?;
    Ok((span, total))
}

fn valid_body_length(response: &ureq::http::Response<ureq::Body>, expected: u64) -> bool {
    response
        .headers()
        .get("Content-Length")
        .is_none_or(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()) == Some(expected))
}

fn strong_etag(tag: &HeaderValue) -> bool {
    let bytes = tag.as_bytes();
    bytes.len() >= 2 && bytes.starts_with(b"\"") && bytes.ends_with(b"\"")
}

pub(super) fn read_body(
    response: ureq::http::Response<ureq::Body>,
    expected: u64,
) -> Result<Vec<u8>, Failure> {
    let mut reader = response.into_body().into_reader();
    read_part(&mut reader, expected, true)
}

/// A Direct Play grant alone must not authorize exporting video or audio.
pub(super) fn check_download(server: &Server, item: Uuid, length: u64) -> Result<(), &'static str> {
    let probe = server.download_probe(item).map_err(|e| match e {
        Failure::Denied | Failure::InvalidReply => {
            "This account cannot download the movie. Check Jellyfin download permission."
        }
        _ => e.message(),
    })?;
    if content_length(&probe, 0, 0).ok() != Some(length) {
        return Err("The Jellyfin file changed. Reopen the movie.");
    }
    read_body(probe, 1).map_err(|e| e.message())?;
    Ok(())
}

fn read_part(reader: &mut impl Read, expected: u64, last: bool) -> Result<Vec<u8>, Failure> {
    let mut data = vec![0; expected as usize];
    reader
        .read_exact(&mut data)
        .map_err(|_| Failure::Unavailable)?;
    if last && reader.read(&mut [0]).map_err(|_| Failure::Unavailable)? != 0 {
        return Err(Failure::InvalidRange);
    }
    Ok(data)
}

/// One live HTTP body per decoder. Keep random probes small and extend the
/// next contiguous request. The demuxer can start processing the first chunk
/// while the rest of the range is still travelling over the network.
#[derive(Default)]
struct PlaybackReader {
    next: Option<u64>,
    body: Option<(u64, ureq::BodyReader<'static>)>,
}

impl PlaybackReader {
    fn fetch(
        &mut self,
        source: &mut Original,
        server: &Server,
        offset: u64,
    ) -> Result<Vec<u8>, Failure> {
        let sequential = self.next.take() == Some(offset);
        if let Some((end, body)) = self.body.take()
            && sequential
        {
            match self.chunk(body, offset, end, source.length) {
                Ok(bytes) => return Ok(bytes),
                // A long pause can let the origin close the body, and a
                // stall ends at the idle limit. Restart once at the first
                // byte not yet delivered.
                Err(Failure::Unavailable) => {}
                Err(reason) => return Err(reason),
            }
        }
        let span = if sequential { STREAM_RANGE } else { BLOCK };
        let end = (offset + span).min(source.length);
        let budget = if end - offset > BLOCK {
            RangeBudget::Sequential
        } else {
            RangeBudget::Standard
        };
        let reply = source.read_range(server, offset, end - 1, budget)?;
        self.chunk(reply.into_body().into_reader(), offset, end, source.length)
    }

    fn chunk(
        &mut self,
        mut body: ureq::BodyReader<'static>,
        offset: u64,
        end: u64,
        length: u64,
    ) -> Result<Vec<u8>, Failure> {
        // A small file fits into the initial range, including any tail index.
        if length <= BLOCK && offset == 0 {
            return read_part(&mut body, end, true);
        }
        let size = STREAM_CHUNK.min(end - offset);
        let bytes = read_part(&mut body, size, offset + size == end)?;
        self.next = Some(offset + size);
        if offset + size < end {
            self.body = Some((end, body));
        }
        Ok(bytes)
    }
}

/// Most recently read range first. A seek can start anywhere within a range.
/// Only the Vec handles move on hits. Evict before allocating the next body.
#[derive(Default)]
pub(super) struct BlockCache {
    blocks: Vec<(u64, Vec<u8>)>,
}

impl BlockCache {
    /// The block that was read last.
    fn newest(&self) -> &[u8] {
        self.blocks.first().map_or(&[], |(_, data)| data)
    }

    pub(super) fn read(
        &mut self,
        offset: u64,
        fetch: impl FnOnce() -> Result<Vec<u8>, Failure>,
    ) -> Result<&[u8], Failure> {
        if let Some(index) = self
            .blocks
            .iter()
            .position(|(base, bytes)| (*base..*base + bytes.len() as u64).contains(&offset))
        {
            self.blocks[..=index].rotate_right(1);
        } else {
            if self.blocks.len() == MAX_BLOCKS {
                self.blocks.pop();
            }
            let data = fetch().inspect_err(|_| self.blocks.clear())?;
            self.blocks.insert(0, (offset, data));
        }
        let (base, data) = &self.blocks[0];
        Ok(&data[(offset - base) as usize..])
    }
}

/// A film with a read that failed, and what was read since.
struct Broken {
    location: String,
    /// Where in the file.
    offset: u64,
    /// When it was asked for, and when it failed: a server can hang for seconds in between. libmpv
    /// asks for it again by itself, and as long as nothing comes that is all one read.
    began: Instant,
    failed: Instant,
    /// When the bytes right before it came. None when the engine had gone somewhere else for it.
    followed: Option<Instant>,
    /// The first and the last read that went well after it.
    first_well: Option<Instant>,
    well: Option<Instant>,
    /// The first one that brought what had failed.
    resumed: Option<Instant>,
}

/// The engine takes a failed read for an end of the file, and asks nobody why. The stream can be
/// closed before a shell looks.
static BROKEN: LazyLock<Mutex<VecDeque<Broken>>> = LazyLock::new(Mutex::default);
const MAX_BROKEN: usize = 32;
/// So long a film has to play on from what had failed before the break is over.
const PLAYS_ON: Duration = Duration::from_millis(500);

/// Where the last read that went well ended at each address, and when.
fn read_to() -> MutexGuard<'static, HashMap<String, (u64, Instant)>> {
    static READ_TO: LazyLock<Mutex<HashMap<String, (u64, Instant)>>> =
        LazyLock::new(Mutex::default);
    READ_TO.lock().unwrap_or_else(PoisonError::into_inner)
}

fn broken() -> MutexGuard<'static, VecDeque<Broken>> {
    BROKEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A read of the stream at `location` from `offset` on, asked for at `began`, brought `count` bytes,
/// or failed.
fn remember(location: &str, began: Instant, offset: u64, count: Option<usize>) {
    let now = Instant::now();
    let mut broken = broken();
    let Some(count) = count else {
        let last = read_to().get(location).copied();
        let follows = last.filter(|(end, _)| *end == offset).map(|(_, at)| at);
        let before = broken.iter().find(|it| it.location == location);
        let (began, followed) = before
            .filter(|it| it.first_well.is_none())
            .map_or((began, follows), |it| (it.began, it.followed));
        broken.retain(|it| it.location != location);
        if broken.len() == MAX_BROKEN {
            broken.pop_front();
        }
        broken.push_back(Broken {
            location: location.to_owned(),
            offset,
            began,
            failed: now,
            followed,
            first_well: None,
            well: None,
            resumed: None,
        });
        return;
    };
    let end = (offset + count as u64, now);
    let mut read_to = read_to();
    match read_to.get_mut(location) {
        Some(last) => *last = end,
        None => drop(read_to.insert(location.to_owned(), end)),
    }
    drop(read_to);
    if let Some(it) = broken.iter_mut().find(|it| it.location == location) {
        it.first_well.get_or_insert(now);
        it.well = Some(now);
        if (offset..offset + count as u64).contains(&it.offset) {
            it.resumed.get_or_insert(now);
        }
    }
}

/// Nothing broke at `location`.
fn forget(location: &str) {
    read_to().remove(location);
    broken().retain(|it| it.location != location);
}

/// For the tests of the engine, which have no server: see [`remember`].
#[cfg(any(test, feature = "loopback-fixtures"))]
#[doc(hidden)]
pub fn stream_read(location: &str, began: Instant, offset: u64, count: Option<usize>) {
    remember(location, began, offset, count);
}

/// The stream that is open at each address. A row that opens again does so while its old stream can
/// still be reading, and what happens to that one says nothing of the new one.
fn openings() -> MutexGuard<'static, HashMap<String, u64>> {
    static OPENINGS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);
    OPENINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Opening {
    location: String,
    number: u64,
}

impl Opening {
    /// What became of the stream before this one is over.
    fn begin(location: &str) -> Self {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        openings().insert(location.to_owned(), number);
        forget(location);
        Self {
            location: location.to_owned(),
            number,
        }
    }

    fn remember(&self, began: Instant, offset: u64, count: Option<usize>) {
        let openings = openings();
        if openings.get(&self.location) == Some(&self.number) {
            remember(&self.location, began, offset, count);
        }
    }

    /// The song was taken away, which is no lost connection.
    fn refused(&self) {
        let openings = openings();
        if openings.get(&self.location) == Some(&self.number) {
            forget(&self.location);
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let mut openings = openings();
        if openings.get(&self.location) == Some(&self.number) {
            openings.remove(&self.location);
            read_to().remove(&self.location);
        }
    }
}

/// Whether the stream at `location` stopped because the server or the account went away, and not
/// because everything was read. A read that goes well does not end that: at the false end libmpv
/// reads the tail of the file for a last picture, and before it plays what it had. See
/// [`goes_on`].
#[must_use]
pub fn broke_off(location: &str) -> bool {
    broken().iter().any(|it| it.location == location)
}

/// Whether something had come from where the viewer had sought to, at `sought`, before the stream at
/// `location` stopped there. libmpv says that a seek has arrived also when the first read of it failed.
#[must_use]
pub fn arrived_before_break(location: &str, sought: Option<Instant>) -> bool {
    let broken = broken();
    let it = broken.iter().find(|it| it.location == location);
    it.and_then(|it| it.followed)
        .zip(sought)
        .is_some_and(|(came, sought)| came > sought)
}

/// The film at `location` has its playhead at a real place now. `sought`: the last seek of the
/// viewer. `plays`: since when it has been going forward by itself, and its last step so far. A
/// break is over in three cases:
/// - the server answered to a seek that came after the failure;
/// - the film plays on from what had failed;
/// - the viewer sought while the read that failed was still waiting, and the film plays on from what
///   came after it. The seek alone proves nothing here: it can stay in what was read before.
pub fn goes_on(location: &str, sought: Option<Instant>, plays: Option<(Instant, Instant)>) {
    let plays_from = |from: Option<Instant>| {
        plays.zip(from).is_some_and(|((since, last), from)| {
            last.saturating_duration_since(since.max(from)) >= PLAYS_ON
        })
    };
    let over = |it: &Broken| {
        let answered = sought.is_some_and(|at| at > it.failed && it.well > Some(at));
        let left = sought.is_some_and(|at| at > it.began && it.first_well > Some(at));
        answered || plays_from(it.resumed) || left && plays_from(it.first_well)
    };
    broken().retain(|it| it.location != location || !over(it));
}

/// Why a read brought nothing.
enum Stop {
    /// The account or its content policy has left.
    Withdrawn,
    Failed(Failure),
}

/// Absolute seek with a per-original RAM cache. The reader never keeps a
/// session alive. Signing out also prevents further reads of buffered bytes.
pub struct DirectStream {
    /// None for a sidecar or a still: nobody asks how it ended.
    opening: Option<Opening>,
    /// The last read lost the connection.
    failed: bool,
    _initial_subtitle: Option<super::subtitle_loader::SubtitleFile>,
    source: Original,
    offset: u64,
    cache: BlockCache,
    reader: PlaybackReader,
    _preview: Option<PreviewLease>,
    _focus: Option<FocusLease>,
    _intro: Option<IntroLease>,
    _audio: Option<audio::Lease>,
    _clip: Option<clip::ClipLease>,
    _subtitles: Option<SubtitleLease>,
}

impl DirectStream {
    fn audio_only(source: Original) -> Self {
        Self {
            opening: None,
            failed: false,
            source,
            _initial_subtitle: None,
            offset: 0,
            cache: BlockCache::default(),
            reader: PlaybackReader::default(),
            _preview: None,
            _focus: None,
            _intro: None,
            _clip: None,
            _subtitles: None,
            _audio: None,
        }
    }

    pub fn open(location: &str) -> Option<Self> {
        if location.ends_with("/audio.m4a") {
            return audio::open(location).ok();
        }
        if let Some(source) = still::take(location) {
            return Some(Self::audio_only(source));
        }
        // Resolve a saved edition only when the decoder reaches that row.
        // Never hold the registry or handoff locks during network access.
        let saved = music::open(location).or_else(|| saved::open(location));
        // The address of a film of the library opens as it is once. After that the server is asked.
        let given = saved.is_some() || pending().contains_key(location);
        let saved = saved.or_else(|| (!given).then(|| again::open(location)).flatten());
        // Publish the preview lease before releasing the handoff lock. A
        // concurrent capability query sees either the pending or the open item.
        let mut handoffs = pending();
        let entry = saved.or_else(|| handoffs.remove(location))?;
        if entry.source.server.upgrade()?.stopped() {
            return None;
        }
        // A queued song can wait through a long track or pause. Its bounded
        // grant follows this profile and is retired on replacement or logout.
        if matches!(entry.source.grant, Grant::Music(_)) {
            if !entry.source.grant.active() {
                return None;
            }
            again::opened(location, &entry);
            return Some(Self {
                opening: Some(Opening::begin(location)),
                ..Self::audio_only(entry.source)
            });
        }
        if entry.created.elapsed() > LIFETIME {
            return None;
        }
        again::opened(location, &entry);
        let opening = Opening::begin(location);
        let preview = Uuid::parse_str(&entry.source.version).ok().map(|version| {
            PreviewLease::register(
                location,
                entry.source.server.clone(),
                entry.source.item,
                version,
            )
        });
        let focus = FocusLease::register(
            location,
            entry.source.server.clone(),
            entry.source.item,
            entry.source.item_chapters,
            entry.verified_scenes,
            Uuid::parse_str(&entry.source.version).ok(),
        );
        // Another edition is a title of its own, with marks on its own clock.
        let of_file = match entry.source.item_chapters {
            true => Some(entry.source.item),
            false => Uuid::parse_str(&entry.source.version).ok(),
        };
        let intro =
            of_file.map(|item| IntroLease::register(location, entry.source.server.clone(), item));
        let subtitles = SubtitleLease::register(
            location,
            entry.source.server.clone(),
            entry.source.item,
            &entry.source.version,
            entry.source.item_chapters.then_some(entry.source.length),
            entry.subtitles,
            entry.initial.chosen,
        );
        let (cache, reader) = match entry.first_range {
            Some(bytes) => {
                let next = Some(bytes.len() as u64);
                (
                    BlockCache {
                        blocks: vec![(0, bytes)],
                    },
                    PlaybackReader { next, body: None },
                )
            }
            None => (BlockCache::default(), PlaybackReader::default()),
        };
        Some(Self {
            opening: Some(opening),
            failed: false,
            _initial_subtitle: entry.initial.file,
            _audio: audio::Lease::register(location, &entry.source, entry.audio),
            _clip: clip::ClipLease::register(location, &entry.source),
            source: entry.source,
            offset: 0,
            cache,
            reader,
            _preview: preview,
            _focus: Some(focus),
            _intro: intro,
            _subtitles: Some(subtitles),
        })
    }

    pub fn size(&self) -> i64 {
        self.source.length as i64
    }

    pub fn seek_to(&mut self, offset: i64) -> bool {
        if !(0..=self.size()).contains(&offset) {
            return false;
        }
        self.offset = offset as u64;
        true
    }

    /// Return a bounded window for the decoder to copy to its own buffer.
    pub fn read_chunk(&mut self, limit: usize) -> io::Result<&[u8]> {
        let (began, from) = (Instant::now(), self.offset);
        let read = self.read_next(limit);
        // An empty one, at the end or for nothing, says nothing about the server.
        let count = read.as_ref().ok().map(|(_, count)| *count);
        self.failed = count.is_none();
        if count != Some(0)
            && let Some(opening) = &self.opening
        {
            if read.as_ref().is_err_and(|stop| self.is_refusal(stop)) {
                self.failed = false;
                opening.refused();
            } else {
                opening.remember(began, from, count);
            }
        }
        let (start, count) = read.map_err(|stop| match stop {
            Stop::Withdrawn => io::Error::from(io::ErrorKind::PermissionDenied),
            Stop::Failed(failure) => io::Error::other(failure.message()),
        })?;
        Ok(&self.cache.newest()[start..start + count])
    }

    /// A song that the server or the content policy does not give any more ends as before. Only a
    /// server that is not reached, or has no time, is a lost connection. A film does not ask.
    fn is_refusal(&self, stop: &Stop) -> bool {
        matches!(self.source.grant, Grant::Music(_))
            && !matches!(
                stop,
                Stop::Failed(Failure::Unavailable | Failure::RateLimited)
            )
    }

    /// The last read of this song lost the connection: see [`hold_break`].
    pub(super) fn held(&self) -> Option<Held> {
        let opening = self.opening.as_ref().filter(|_| self.failed)?;
        matches!(self.source.grant, Grant::Music(_)).then(|| Held {
            location: opening.location.clone(),
            grant: self.source.grant.clone(),
            server: self.source.server.clone(),
        })
    }

    /// Where the window is in the newest block of the cache, and how long it is.
    fn read_next(&mut self, limit: usize) -> Result<(usize, usize), Stop> {
        let denied = || Stop::Withdrawn;
        let server = self
            .source
            .server
            .upgrade()
            .filter(|s| !s.stopped())
            .ok_or_else(denied)?;
        if !self.source.grant.active() {
            return Err(denied());
        }
        if limit == 0 || self.offset == self.source.length {
            return Ok((0, 0));
        }
        let data = self
            .cache
            .read(self.offset, || {
                self.reader.fetch(&mut self.source, &server, self.offset)
            })
            .map_err(Stop::Failed)?;
        if server.stopped() || !self.source.grant.active() {
            return Err(denied());
        }
        let left = data.len();
        let count = limit.min(left);
        self.offset += count as u64;
        Ok((self.cache.newest().len() - left, count))
    }
}
