//! One normal quit, one subsequent launch. The caller owns private mode,
//! resume preferences, explicit launch arguments and starting paused.
//!
//! A profile has one document for each [`Slot`], and a quit leaves one of them: it writes its
//! own and then drops the others. An earlier version does not know every slot, and a crash can
//! come between the two steps, so a launch may find more than one. The one that was written
//! last is the queue ([`latest`]), and the launch drops the rest.
use crate::jellyfin;
use crate::media_lanes::MediaLane;
use crate::parent_steps;
use crate::playlist::{Playlist, PlaylistItem, RepeatMode};
use crate::playlist_library::PlaylistSource;
use crate::url_resolver::{self, UrlRoute};
use crate::youtube_access::YoutubeVideo;
use crate::youtube_open;
use serde::{Deserialize, Serialize, de};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

mod added;
mod play_next;
pub use added::{forget_added, has_source};
pub use play_next::forget_play_next;

const STATE: &str = "queue-resume.json";
const JELLYFIN_STATE: &str = "queue-resume-jellyfin.json";
const YOUTUBE_STATE: &str = "queue-resume-youtube.json";
const LOCAL_VERSION: u32 = 1;
const MIXED_VERSION: u32 = 2;
const NETWORK_VERSION: u32 = 3;
const WATCH: &str = "https://www.youtube.com/watch?v=";
/// A longer queue is not kept over a quit.
pub const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
// Same start-time range as url_start.
const MAX_SECONDS: f64 = 10_000_000.0;

/// Which document of a profile a queue is kept in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot {
    /// The one every version reads, and takes away as it reads.
    Shared,
    /// A queue that stops in a Jellyfin title, left by a shell with an engine of
    /// its own. Such a shell from before #1476 would take it from the shared
    /// document and then drop it, so it never sees this one.
    Jellyfin,
    /// A queue that waits for Play: it stops at a YouTube page (#1313), or nothing was open and films
    /// of Play Next were left (#1827). It opens only when the viewer
    /// presses Play, and until then the document stays. An earlier version would take it
    /// from the shared document and drop it.
    YouTube,
}

impl Slot {
    /// In the order that wins when two documents have the same time.
    pub(crate) const ALL: [Self; 3] = [Self::Shared, Self::Jellyfin, Self::YouTube];
}

/// The working order, including duplicates and Play Next insertions.
#[derive(Clone, Debug, PartialEq)]
pub struct ResumeQueue {
    pub entries: Vec<Entry>,
    /// Zero-based occurrence in `entries`.
    pub index: usize,
    /// Seconds into the current file.
    pub position: f64,
    /// Older documents have no playback override and use the profile defaults.
    pub playback: Option<Playback>,
}

/// Local files use the original bare path representation. Network entries
/// persist only credential-free references, never auth tokens, passwords,
/// headers, titles or live decoder handoffs.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Entry {
    Local(PathBuf),
    YouTube(Video),
    Jellyfin(JellyfinEntry),
    Smb(SmbEntry),
    Http(HttpEntry),
}

/// Credential-free Jellyfin reference bound to the active viewing profile.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JellyfinRef {
    pub profile: String,
    pub item: Uuid,
    pub edition: String,
}

impl JellyfinRef {
    pub fn to_playlist_source(&self) -> PlaylistSource {
        PlaylistSource::Jellyfin {
            profile: self.profile.clone(),
            item: self.item,
            edition: self.edition.clone(),
        }
    }

    pub fn valid(&self) -> bool {
        self.to_playlist_source().valid_with_album(true)
    }

    /// An unavailable, non-granting row that still persists this reference
    /// on the next normal quit.
    pub fn unavailable_row(&self) -> String {
        jellyfin::resume_placeholder(&self.profile, self.item, &self.edition)
    }
}

/// Persisted Jellyfin row wrapper (`{"jellyfin": {...}}`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct JellyfinEntry {
    jellyfin: JellyfinRef,
    /// A film of Play Next that has not played. Kept beside the document, see [`play_next`].
    #[serde(skip)]
    waits: bool,
}

impl JellyfinEntry {
    pub fn reference(&self) -> &JellyfinRef {
        &self.jellyfin
    }

    fn capture(url: &str) -> Option<Self> {
        let (profile, item, edition) = jellyfin::resume_pin(url)?;
        let reference = JellyfinRef {
            profile,
            item,
            edition,
        };
        reference.valid().then_some(Self {
            jellyfin: reference,
            waits: false,
        })
    }
}

/// Persisted SMB share path without username or password (`{"smb": "smb://..."}`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SmbEntry {
    smb: String,
}

impl SmbEntry {
    pub fn url(&self) -> &str {
        &self.smb
    }

    fn capture(url: &str) -> Option<Self> {
        sanitize_smb(url, true).map(|smb| Self { smb })
    }

    fn validate_stored(url: &str) -> Option<Self> {
        sanitize_smb(url, false).map(|smb| Self { smb })
    }
}

/// Persisted direct HTTP(S) media URL without credentials, tokens or headers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct HttpEntry {
    http: String,
}

impl HttpEntry {
    pub fn url(&self) -> &str {
        &self.http
    }

    fn capture(url: &str) -> Option<Self> {
        sanitize_http(url, true).map(|http| Self { http })
    }

    fn validate_stored(url: &str) -> Option<Self> {
        sanitize_http(url, false).map(|http| Self { http })
    }
}

// Percent-decode until stable, so `api%5Fkey` and `api%255Fkey` read as
// `api_key`. `None` when the text is still encoded after the bounded passes.
pub(crate) fn fully_decoded(text: &str) -> Option<String> {
    let mut current = text.to_owned();
    for _ in 0..4 {
        let next = String::from_utf8_lossy(&crate::media_formats::percent_decode_lenient(&current))
            .into_owned();
        if next == current {
            return Some(current);
        }
        current = next;
    }
    None
}

pub(crate) fn contains_credential_marker(text: &str) -> bool {
    let Some(decoded) = fully_decoded(text) else {
        return true;
    };
    let lower = decoded.to_ascii_lowercase();
    [
        "bearer ",
        "authorization:",
        "cookie:",
        "cookie=",
        "x-emby-token",
        "password=",
        "passwd=",
        "secret=",
        "credential=",
        "api_key=",
        "apikey=",
        "token=",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn valid_host_port(authority: &str) -> bool {
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return false;
        };
        if host.is_empty() {
            return false;
        }
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    !host.is_empty()
        && !host.contains(':')
        && port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn sanitize_smb(url: &str, strip_userinfo: bool) -> Option<String> {
    if url.len() > MAX_PATH_BYTES
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains('?')
        || url.contains('#')
    {
        return None;
    }
    let rest = if strip_userinfo {
        let (scheme, rest) = url.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("smb") {
            return None;
        }
        rest
    } else {
        url.strip_prefix("smb://")?
    };
    let (authority, path) = rest.split_once('/')?;
    if path.is_empty() || path.split('/').any(|segment| segment == "..") {
        return None;
    }
    let host_port = if strip_userinfo {
        authority.rsplit_once('@').map_or(authority, |(_, h)| h)
    } else {
        if authority.contains('@') {
            return None;
        }
        authority
    };
    if !valid_host_port(host_port) {
        return None;
    }
    let normalized = format!("smb://{host_port}/{path}");
    if normalized.len() > MAX_PATH_BYTES || contains_credential_marker(&normalized) {
        return None;
    }
    Some(normalized)
}

pub(crate) fn sensitive_query_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "auth"
            | "authorization"
            | "api_key"
            | "apikey"
            | "key"
            | "secret"
            | "sig"
            | "signature"
            | "password"
            | "passwd"
            | "pwd"
            | "pass"
            | "cookie"
            | "session"
            | "sessionid"
            | "sid"
            | "jwt"
            | "bearer"
            | "credential"
            | "credentials"
            | "expires"
            | "expire"
            | "exp"
            | "policy"
            | "key-pair-id"
            | "hdnts"
            | "hdnea"
            | "hmac"
            | "hash"
            | "sas"
            | "sv"
            | "se"
            | "sp"
            | "sr"
            | "x-amz-signature"
            | "x-amz-credential"
            | "x-amz-security-token"
            | "x-goog-signature"
            | "x-goog-credential"
            | "x-emby-token"
            | "mediabrowser"
    ) || [
        "token",
        "secret",
        "password",
        "passwd",
        "auth",
        "signature",
        "credential",
        "cookie",
        "apikey",
        "api_key",
        "session",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn sanitize_http(url: &str, normalize_scheme: bool) -> Option<String> {
    if url.len() > MAX_PATH_BYTES
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains('#')
        || contains_credential_marker(url)
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme_lower = if normalize_scheme {
        if scheme.eq_ignore_ascii_case("http") {
            "http"
        } else if scheme.eq_ignore_ascii_case("https") {
            "https"
        } else {
            return None;
        }
    } else if scheme == "http" || scheme == "https" {
        scheme
    } else {
        return None;
    };
    let normalized = format!("{scheme_lower}://{rest}");
    if youtube_open::is_youtube_url(&normalized)
        || url_resolver::url_route(&normalized) != UrlRoute::Direct
    {
        return None;
    }
    let (before_query, query) = match rest.split_once('?') {
        Some((before, q)) => (before, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = before_query.split_once('/')?;
    if path.is_empty() || authority.contains('@') || !valid_host_port(authority) {
        return None;
    }
    let host = youtube_open::url_host(&normalized)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if youtube_open::host_matches_domain(&host, "googlevideo.com") {
        return None;
    }
    if let Some(query) = query {
        if query.is_empty() {
            return None;
        }
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=')?;
            // Match the key a server reads, not its spelling in the URL.
            let key = fully_decoded(key)?;
            if key.is_empty() || value.is_empty() || key.contains('%') || sensitive_query_key(&key)
            {
                return None;
            }
        }
    }
    Some(normalized)
}

/// Only capture and the bounded reader can create a video. This keeps
/// restoration infallible after validating the selected file on the worker.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Video {
    youtube_id: String,
}

impl Video {
    fn capture(url: &str) -> Option<Self> {
        if url.len() > MAX_PATH_BYTES {
            return None;
        }
        // Only the ID is kept, so nothing else of the address can reach the document.
        let page = YoutubeVideo::from_page(url, None, None)?;
        Some(Self {
            youtube_id: page.page_url.strip_prefix(WATCH)?.to_owned(),
        })
    }

    fn page(&self) -> String {
        format!("{WATCH}{}", self.youtube_id)
    }
}

/// The restored rows that still wait for authorization, with the reference
/// each of them persists.
pub fn unauthorized_rows(list: &Playlist) -> Vec<(PlaylistItem, JellyfinRef)> {
    list.items()
        .iter()
        .filter_map(|item| {
            let PlaylistItem::Url(url) = item else {
                return None;
            };
            jellyfin::is_resume_placeholder(url).then_some(())?;
            let entry = JellyfinEntry::capture(url)?;
            Some((item.clone(), entry.jellyfin))
        })
        .collect()
}

/// Forgetting a source must also cover the same YouTube page queued under a
/// share link or the same SMB share queued with stripped userinfo.
pub fn contains_source(list: &Playlist, source: &PlaylistItem) -> bool {
    if list.items().contains(source) {
        return true;
    }
    let PlaylistItem::Url(url) = source else {
        return false;
    };
    if let Some(removed) = YoutubeVideo::from_page(url, None, None) {
        return list.items().iter().any(|item| {
            matches!(item, PlaylistItem::Url(page) if YoutubeVideo::from_page(page, None, None)
                .is_some_and(|video| video.page_url == removed.page_url))
        });
    }
    if let Some(removed) = sanitize_smb(url, true) {
        return list.items().iter().any(|item| {
            matches!(item, PlaylistItem::Url(other) if sanitize_smb(other, true).as_deref() == Some(removed.as_str()))
        });
    }
    false
}

impl Entry {
    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path),
            Self::YouTube(_) | Self::Jellyfin(_) | Self::Smb(_) | Self::Http(_) => None,
        }
    }

    pub fn jellyfin_ref(&self) -> Option<&JellyfinRef> {
        match self {
            Self::Jellyfin(entry) => Some(entry.reference()),
            _ => None,
        }
    }

    fn capture(item: &PlaylistItem) -> Option<Self> {
        match item {
            PlaylistItem::Local(path) => Some(Self::Local(path.clone())),
            PlaylistItem::Url(url) => {
                if jellyfin::is_direct_play(url) {
                    JellyfinEntry::capture(url).map(Self::Jellyfin)
                } else if youtube_open::is_youtube_url(url) {
                    Video::capture(url).map(Self::YouTube)
                } else if url.len() >= 6 && url[..6].eq_ignore_ascii_case("smb://") {
                    SmbEntry::capture(url).map(Self::Smb)
                } else if url.split_once("://").is_some_and(|(scheme, _)| {
                    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
                }) {
                    HttpEntry::capture(url).map(Self::Http)
                } else {
                    None
                }
            }
        }
    }

    fn into_item(self) -> Option<PlaylistItem> {
        match self {
            Self::Local(path) => Some(PlaylistItem::Local(path)),
            Self::YouTube(video) => Some(PlaylistItem::Url(video.page())),
            Self::Smb(entry) => Some(PlaylistItem::Url(entry.smb)),
            Self::Http(entry) => Some(PlaylistItem::Url(entry.http)),
            Self::Jellyfin(_) => None,
        }
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::Local(path) => path.as_os_str().len(),
            Self::YouTube(video) => video.youtube_id.len(),
            Self::Jellyfin(entry) => {
                entry.jellyfin.profile.len() + 36 + entry.jellyfin.edition.len()
            }
            Self::Smb(entry) => entry.smb.len(),
            Self::Http(entry) => entry.http.len(),
        }
    }
}

// Avoid buffering arbitrary nested JSON while trying untagged alternatives.
impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Row;
        impl<'de> de::Visitor<'de> for Row {
            type Value = Entry;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a local path or credential-free network entry")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<Entry, E> {
                Ok(Entry::Local(path.into()))
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Entry, M::Error> {
                let key: String = map
                    .next_key()?
                    .ok_or_else(|| de::Error::custom("empty entry object"))?;
                let entry = match key.as_str() {
                    "youtube_id" => {
                        let youtube_id: String = map.next_value()?;
                        let video = Video { youtube_id };
                        // A suffix on a valid ID must invalidate the entire document.
                        if video.youtube_id.len() != 11
                            || YoutubeVideo::from_page(&video.page(), Some(&video.youtube_id), None)
                                .is_none()
                        {
                            return Err(de::Error::custom("invalid video ID"));
                        }
                        Entry::YouTube(video)
                    }
                    "jellyfin" => {
                        let reference: JellyfinRef = map.next_value()?;
                        if !reference.valid() {
                            return Err(de::Error::custom("invalid Jellyfin reference"));
                        }
                        Entry::Jellyfin(JellyfinEntry {
                            jellyfin: reference,
                            waits: false,
                        })
                    }
                    "smb" => {
                        let url: String = map.next_value()?;
                        let entry = SmbEntry::validate_stored(&url)
                            .ok_or_else(|| de::Error::custom("invalid SMB entry"))?;
                        Entry::Smb(entry)
                    }
                    "http" => {
                        let url: String = map.next_value()?;
                        let entry = HttpEntry::validate_stored(&url)
                            .ok_or_else(|| de::Error::custom("invalid HTTP entry"))?;
                        Entry::Http(entry)
                    }
                    _ => return Err(de::Error::custom("unknown queue entry key")),
                };
                if map.next_key::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::custom("unexpected extra field in queue entry"));
                }
                Ok(entry)
            }
        }
        deserializer.deserialize_any(Row)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playback {
    repeat: RepeatMode,
    auto_advance: bool,
    /// Empty for natural order, otherwise a permutation of occurrence indices.
    #[serde(deserialize_with = "read_entries")]
    order: Vec<usize>,
    /// The lane the queue played in. Only Music is written, so a shell without
    /// lanes keeps writing the document it always wrote.
    #[serde(default, skip_serializing_if = "is_video_lane")]
    lane: MediaLane,
}

fn is_video_lane(lane: &MediaLane) -> bool {
    *lane == MediaLane::Video
}

impl Playback {
    fn valid(&self, len: usize) -> bool {
        if self.order.is_empty() {
            return true;
        }
        let mut seen = vec![false; len];
        self.order.len() == len
            && self
                .order
                .iter()
                .all(|&i| i < len && !std::mem::replace(&mut seen[i], true))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<'a> {
    version: u32,
    #[serde(deserialize_with = "read_paths")]
    paths: Cow<'a, [Entry]>,
    index: usize,
    position: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current: Option<Current>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playback: Option<Playback>,
}

// Over a million empty strings fit under the byte limit. Stop while
// decoding the array, before allocating a PathBuf for every one of them.
fn read_paths<'de, 'a, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<Cow<'a, [Entry]>, D::Error> {
    read_entries(deserializer).map(Cow::Owned)
}

fn read_entries<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: de::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Entries<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Entries<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded array of queue entries")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut paths = Vec::new();
            while let Some(path) = seq.next_element()? {
                if paths.len() == MAX_ENTRIES {
                    return Err(de::Error::custom("too many queue entries"));
                }
                paths.push(path);
            }
            Ok(paths)
        }
    }
    deserializer.deserialize_seq(Entries(std::marker::PhantomData))
}

/// What was known of the current file at the quit.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Current {
    Seen(Fingerprint),
    Unknown(Unknown),
}

/// Its disk or server did not answer. The file that is there at the next launch is taken for it.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Unknown {
    NoAnswer,
}

// As in local_catalog, the time of the last change of a Unix file catches a replacement even when
// size and modification time match. No media scan or content hashing.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fingerprint {
    size: u64,
    modified: SystemTime,
    // Device, inode, and the seconds and nanoseconds of the last change.
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: SystemTime,
}

fn open_regular(path: &Path) -> io::Result<Option<(File, fs::Metadata)>> {
    if !path.symlink_metadata()?.is_file() {
        return Ok(None);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    Ok(meta.is_file().then_some((file, meta)))
}

impl ResumeQueue {
    /// Local path of the current occurrence, when it is a local file.
    pub fn current_path(&self) -> Option<&Path> {
        self.entries.get(self.index)?.local_path()
    }

    /// Credential-free Jellyfin references in queue order.
    pub fn jellyfin_refs(&self) -> Vec<JellyfinRef> {
        self.entries
            .iter()
            .filter_map(Entry::jellyfin_ref)
            .cloned()
            .collect()
    }

    /// One unavailable, non-granting row per Jellyfin reference, in queue
    /// order. Used when the rows cannot be re-authorized at restore time.
    pub fn unavailable_jellyfin_rows(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(Entry::jellyfin_ref)
            .map(JellyfinRef::unavailable_row)
            .collect()
    }

    /// True when the current occurrence is a Jellyfin row.
    pub fn current_is_jellyfin(&self) -> bool {
        matches!(self.entries.get(self.index), Some(Entry::Jellyfin(_)))
    }

    /// True when the current occurrence is a YouTube page. It opens when the viewer presses
    /// Play: a launch asks YouTube for nothing.
    pub fn current_is_youtube(&self) -> bool {
        matches!(self.entries.get(self.index), Some(Entry::YouTube(_)))
    }

    /// True when the current occurrence is not to be opened at the launch. The shell shows the
    /// queue and says what it waits for.
    pub fn current_waits(&self) -> bool {
        self.current_is_jellyfin() || self.current_is_youtube()
    }

    /// The document a shell with an engine of its own keeps this queue in.
    pub fn slot(&self) -> Slot {
        if self.current_is_jellyfin() {
            Slot::Jellyfin
        } else if self.current_is_youtube() {
            Slot::YouTube
        } else {
            Slot::Shared
        }
    }

    /// True when any row requires profile-bound Jellyfin re-authorization.
    pub fn has_jellyfin(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry, Entry::Jellyfin(_)))
    }

    /// Resolve the current occurrence to a playable item using freshly
    /// authorized `okpjellyfin://` stream URIs (in queue order). Returns `None`
    /// for a YouTube cursor or an unavailable/unauthorized Jellyfin cursor so
    /// relaunch never substitutes a replacement row.
    pub fn current_source(&self, jellyfin_streams: &[String]) -> Option<PlaylistItem> {
        let entry = self.entries.get(self.index)?;
        match entry {
            Entry::Local(path) => Some(PlaylistItem::Local(path.clone())),
            Entry::Smb(smb) => Some(PlaylistItem::Url(smb.smb.clone())),
            Entry::Http(http) => Some(PlaylistItem::Url(http.http.clone())),
            Entry::YouTube(_) => None,
            Entry::Jellyfin(_) => {
                let jf_index = self.entries[..self.index]
                    .iter()
                    .filter(|e| matches!(e, Entry::Jellyfin(_)))
                    .count();
                let stream = jellyfin_streams.get(jf_index)?;
                if !jellyfin::is_direct_play(stream)
                    || jellyfin::is_unavailable_playlist_stream(stream)
                {
                    return None;
                }
                Some(PlaylistItem::Url(stream.clone()))
            }
        }
    }

    fn version(&self) -> u32 {
        if self
            .entries
            .iter()
            .all(|entry| matches!(entry, Entry::Local(_)))
        {
            LOCAL_VERSION
        } else if self
            .entries
            .iter()
            .all(|entry| matches!(entry, Entry::Local(_) | Entry::YouTube(_)))
        {
            MIXED_VERSION
        } else {
            NETWORK_VERSION
        }
    }

    /// Never silently drop an unsupported row or change a duplicate's index.
    pub fn capture(list: &Playlist, position: f64) -> Option<Self> {
        if let PlaylistItem::Url(url) = list.current()?
            && jellyfin::is_unavailable_playlist_stream(url)
        {
            return None;
        }
        Self::capture_rows(list, position)
    }

    /// The queue around a title that did not open: a Jellyfin one still waits for its account
    /// or its server, a YouTube page for Play. `position` is where it starts then.
    pub fn capture_waiting(list: &Playlist, position: f64) -> Option<Self> {
        Self::capture_rows(list, position).filter(Self::current_waits)
    }

    /// The queue that waits for Play with nothing open, whatever is in front. It goes into
    /// [`Slot::YouTube`].
    pub fn capture_for_play(list: &Playlist, position: f64) -> Option<Self> {
        Self::capture_rows(list, position)
    }

    fn capture_rows(list: &Playlist, position: f64) -> Option<Self> {
        if list.len() > MAX_ENTRIES {
            return None;
        }
        let index = list.current_index()?;
        let entries: Vec<Entry> = list
            .items()
            .iter()
            .map(Entry::capture)
            .collect::<Option<_>>()?;
        entries.get(index)?;
        Some(Self {
            index,
            position,
            entries,
            playback: Some(Playback {
                repeat: list.repeat(),
                auto_advance: list.auto_advance(),
                order: list.shuffled_order().unwrap_or_default().to_vec(),
                lane: MediaLane::Video,
            }),
        })
    }

    /// The queue without the rows of the local file `gone`, or none when it stops in that file.
    #[must_use]
    pub fn without_file(self, gone: &Path) -> Option<Self> {
        self.without_file_with(gone, false)
    }

    fn without_file_with(mut self, gone: &Path, keep_tail: bool) -> Option<Self> {
        let stays: Vec<bool> = self
            .entries
            .iter()
            .map(|entry| !entry.local_path().is_some_and(|path| same_name(path, gone)))
            .collect();
        let current_stays = *stays.get(self.index)?;
        let remaining = stays.iter().filter(|&&keep| keep).count();
        if remaining == 0 || (!current_stays && !keep_tail) {
            return None;
        }
        if !current_stays {
            self.position = 0.0;
        }
        // Where a row that stays is afterwards.
        let after = |index: usize| stays[..index].iter().filter(|stays| **stays).count();
        self.index = after(self.index).min(remaining - 1);
        if let Some(playback) = &mut self.playback {
            playback.order.retain(|index| stays[*index]);
            for index in &mut playback.order {
                *index = after(*index);
            }
        }
        let mut stays = stays.iter();
        self.entries.retain(|_| stays.next() == Some(&true));
        Some(self)
    }

    /// Remember that the captured queue played in `lane`.
    #[must_use]
    pub fn in_lane(mut self, lane: MediaLane) -> Self {
        if let Some(playback) = &mut self.playback {
            playback.lane = lane;
        }
        self
    }

    /// The lane the queue played in.
    pub fn lane(&self) -> MediaLane {
        self.playback
            .as_ref()
            .map_or(MediaLane::Video, |playback| playback.lane)
    }

    /// Restore the visible rows and the actual traversal independently.
    pub fn restore(self, list: &mut Playlist) -> bool {
        self.restore_with_jellyfin(list, Vec::new())
    }

    /// Restore the visible rows and traversal using freshly authorized
    /// `okpjellyfin://` stream URIs (one per [`Entry::Jellyfin`] in order).
    pub fn restore_with_jellyfin(self, list: &mut Playlist, jellyfin_streams: Vec<String>) -> bool {
        self.current_source(&jellyfin_streams).is_some()
            && self.restore_rows(list, jellyfin_streams)
    }

    /// Restore the rows and traversal even if the current row is unavailable.
    /// The caller must not start anything then.
    pub fn restore_rows(self, list: &mut Playlist, jellyfin_streams: Vec<String>) -> bool {
        if self
            .playback
            .as_ref()
            .is_some_and(|p| !p.valid(self.entries.len()))
        {
            return false;
        }
        let jf_count = self
            .entries
            .iter()
            .filter(|e| matches!(e, Entry::Jellyfin(_)))
            .count();
        if jellyfin_streams.len() != jf_count
            || !jellyfin_streams
                .iter()
                .all(|url| jellyfin::is_direct_play(url))
            || self.index >= self.entries.len()
        {
            return false;
        }
        let mut grants = jellyfin_streams.into_iter();
        let mut items = Vec::with_capacity(self.entries.len());
        for entry in self.entries {
            match entry {
                Entry::Jellyfin(_) => {
                    let Some(stream) = grants.next() else {
                        return false;
                    };
                    items.push(PlaylistItem::Url(stream));
                }
                other => {
                    let Some(item) = other.into_item() else {
                        return false;
                    };
                    items.push(item);
                }
            }
        }
        let current = items[self.index].clone();
        list.reset(items, &current);
        list.set_current_index(self.index);
        if let Some(playback) = self.playback {
            list.set_repeat(playback.repeat);
            list.set_auto_advance(playback.auto_advance);
            list.restore_shuffle(playback.order);
        }
        true
    }

    /// The queue with its local files named without `..`, which a stored queue
    /// may not contain: an M3U names files that way on Unix. `folder` is asked
    /// once per folder, not per row. The current row must be resolved for sure,
    /// or it stays as it is and the save is refused. Another row whose folder is
    /// gone or does not answer within `wait` is named as its text reads, so that
    /// it never costs the rest of the queue.
    fn without_parent_steps(
        &self,
        wait: Duration,
        folder: impl Fn(&Path) -> Option<PathBuf> + Send + 'static,
    ) -> Cow<'_, Self> {
        let split = |entry: &Entry| {
            entry
                .local_path()
                .filter(|path| path.is_absolute())
                .and_then(parent_steps::split)
        };
        let rows: Vec<_> = self.entries.iter().map(split).collect();
        if rows.iter().all(Option::is_none) {
            return Cow::Borrowed(self);
        }
        let mut folders = HashMap::new();
        if let Some(Some((steps, _))) = rows.get(self.index) {
            let Some(found) = folder(steps) else {
                return Cow::Borrowed(self);
            };
            folders.insert(steps.clone(), found);
        }
        let others: Vec<PathBuf> = rows
            .iter()
            .flatten()
            .map(|(steps, _)| steps)
            .filter(|steps| !folders.contains_key(*steps))
            .cloned()
            .collect();
        folders.extend(parent_steps::folders(others, wait, folder));
        let mut queue = self.clone();
        for (entry, row) in queue.entries.iter_mut().zip(rows) {
            if let Some((steps, rest)) = row {
                let found = folders
                    .entry(steps)
                    .or_insert_with_key(|steps| parent_steps::as_written(steps));
                *entry = Entry::Local(found.join(rest));
            }
        }
        Cow::Owned(queue)
    }

    // Check the entire list before probing just the current occurrence (when
    // local). Earlier and future entries may live on disconnected volumes.
    /// `ask` asks for the current file. When its disk fails, or says nothing for as long as `wait`, that
    /// costs no queue. A file that is gone does.
    fn current(
        &self,
        slot: Slot,
        wait: Option<Duration>,
        ask: impl FnOnce(&Path) -> io::Result<Option<Fingerprint>> + Send + 'static,
    ) -> io::Result<Option<Current>> {
        self.check(slot)?;
        let Some(file) = self.current_path() else {
            return Ok(None);
        };
        // Whether an error says that the file is gone is asked of the same disk.
        let look = |path: &Path| {
            ask(path).map_err(|error| {
                let gone = says_gone(&error, path);
                (error, gone)
            })
        };
        let answer = if let Some(wait) = wait {
            let (send, receive) = mpsc::channel();
            let path = file.to_owned();
            // It may never end, and nobody waits for it then.
            std::thread::Builder::new()
                .name("queue-current".into())
                .spawn(move || send.send(look(&path)))?;
            receive
                .recv_timeout(wait)
                .unwrap_or_else(|_| Err((ErrorKind::TimedOut.into(), false)))
        } else {
            look(file)
        };
        match answer {
            Ok(Some(found)) => Ok(Some(Current::Seen(found))),
            Ok(None) => Err(ErrorKind::InvalidInput.into()),
            Err((error, true)) => Err(error),
            Err(_) => Ok(Some(Current::Unknown(Unknown::NoAnswer))),
        }
    }

    fn document(&self, current: Option<Current>) -> Document<'_> {
        Document {
            version: self.version(),
            paths: Cow::Borrowed(&self.entries),
            index: self.index,
            position: self.position,
            current,
            playback: self.playback.clone(),
        }
    }

    /// Whether the queue may be written down and read again. Asks no disk.
    fn check(&self, slot: Slot) -> io::Result<()> {
        if self.index >= self.entries.len() {
            return Err(ErrorKind::InvalidInput.into());
        }
        // Whoever reads another document would open the page, or drop it with the queue. Any row can
        // wait for Play (#1827). A version from before that finds nothing it can use.
        let fits = match slot {
            Slot::YouTube => true,
            Slot::Shared | Slot::Jellyfin => !self.current_is_youtube(),
        };
        if !fits
            || self.entries.len() > MAX_ENTRIES
            || (self.playback.is_none() && self.version() != LOCAL_VERSION)
            || self
                .playback
                .as_ref()
                .is_some_and(|p| !p.valid(self.entries.len()))
            || !(0.0..MAX_SECONDS).contains(&self.position)
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut remaining = MAX_BYTES;
        for entry in &self.entries {
            let len = entry.byte_len();
            if len > MAX_PATH_BYTES || len > remaining {
                return Err(ErrorKind::InvalidInput.into());
            }
            match entry {
                Entry::Local(path) => {
                    if path.components().any(|c| c == Component::ParentDir)
                        || path
                            .file_name()
                            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"._"))
                        || !(PlaylistSource::Local {
                            path: path.to_owned(),
                        })
                        .valid()
                    {
                        return Err(ErrorKind::InvalidInput.into());
                    }
                }
                Entry::YouTube(_) => {}
                Entry::Jellyfin(jf) => {
                    if !jf.jellyfin.valid() {
                        return Err(ErrorKind::InvalidInput.into());
                    }
                }
                Entry::Smb(smb) => {
                    if SmbEntry::validate_stored(&smb.smb).is_none() {
                        return Err(ErrorKind::InvalidInput.into());
                    }
                }
                Entry::Http(http) => {
                    if HttpEntry::validate_stored(&http.http).is_none() {
                        return Err(ErrorKind::InvalidInput.into());
                    }
                }
            }
            remaining -= len;
        }
        Ok(())
    }
}

/// Disks that do not answer, for tests. Absent from application builds.
#[cfg(any(test, feature = "loopback-fixtures"))]
#[doc(hidden)]
pub mod silent_disk {
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::Duration;

    static SILENT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static ANSWERS: Condvar = Condvar::new();

    /// Whoever asks for `path` waits until this is dropped.
    #[must_use]
    pub struct Silence(PathBuf);

    impl Silence {
        pub fn of(path: &Path) -> Self {
            let mut silent = SILENT.lock().unwrap_or_else(PoisonError::into_inner);
            silent.push(path.to_owned());
            Self(path.to_owned())
        }
    }

    impl Drop for Silence {
        fn drop(&mut self) {
            let mut silent = SILENT.lock().unwrap_or_else(PoisonError::into_inner);
            silent.retain(|path| *path != self.0);
            ANSWERS.notify_all();
        }
    }

    pub(super) fn wait(path: &Path) {
        let silent = SILENT.lock().unwrap_or_else(PoisonError::into_inner);
        let is_silent = |silent: &mut Vec<PathBuf>| silent.iter().any(|it| it == path);
        // Never for ever: a test that goes wrong must fail.
        let _ = ANSWERS.wait_timeout_while(silent, Duration::from_secs(60), is_silent);
    }
}

impl Fingerprint {
    /// Whether this is the file of `then`. A drive that is plugged in again can be another device,
    /// and exFAT and FAT number their files anew each time, so neither number counts. They do not
    /// keep the time of the last change either: Linux then shows the modification time in its place.
    fn is_still(&self, then: &Self) -> bool {
        #[cfg(unix)]
        let same = {
            let changed = |it: &Self| (it.identity.2, it.identity.3);
            changed(self) == changed(then) || self.modified_when_changed()
        };
        #[cfg(windows)]
        let same = self.created == then.created;
        same && self.size == then.size && self.modified == then.modified
    }

    #[cfg(unix)]
    fn modified_when_changed(&self) -> bool {
        let (_, _, seconds, nanoseconds) = self.identity;
        let since = self.modified.duration_since(SystemTime::UNIX_EPOCH);
        since.is_ok_and(|modified| {
            (
                i64::try_from(modified.as_secs()),
                i64::from(modified.subsec_nanos()),
            ) == (Ok(seconds), nanoseconds)
        })
    }

    /// `None` when there is something else than a regular file.
    pub(crate) fn of(path: &Path) -> io::Result<Option<Self>> {
        #[cfg(any(test, feature = "loopback-fixtures"))]
        silent_disk::wait(path);
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let Some((_, meta)) = open_regular(path)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.created()?,
        }))
    }
}

/// Whether both name one file, as the system reads names.
pub(crate) fn same_name(one: &Path, other: &Path) -> bool {
    one == other
        || cfg!(windows)
            && one.to_string_lossy().to_lowercase() == other.to_string_lossy().to_lowercase()
}

fn state_path(config_dir: &Path, slot: Slot) -> io::Result<PathBuf> {
    if !config_dir.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(config_dir.join(match slot {
        Slot::Shared => STATE,
        Slot::Jellyfin => JELLYFIN_STATE,
        Slot::YouTube => YOUTUBE_STATE,
    }))
}

/// A startup hint only. The worker still claims and validates the actual
/// handoff. On an I/O error prefer to skip speculative network work.
pub fn may_have_pending_queue(config_dir: &Path) -> bool {
    // A page that waits for Play is nothing to look up either.
    [Slot::Shared, Slot::YouTube].into_iter().any(|slot| {
        state_path(config_dir, slot)
            .and_then(|path| path.try_exists())
            .unwrap_or(true)
    }) || added::is_there(config_dir)
}

/// Atomically replace a profile's pending queue. A rejected save leaves the
/// previous document intact. Call [`clear`] when there is nothing to resume.
pub fn save(config_dir: &Path, queue: &ResumeQueue) -> io::Result<()> {
    prepare(config_dir, queue)?.commit()
}

/// Only the owner may publish a completed save. A slow media probe that
/// finishes after shutdown's deadline can only drop its temporary file.
pub struct PreparedSave {
    staged: tempfile::NamedTempFile,
    path: PathBuf,
}

/// Windows refuses to move or replace a file that another program has open, as a virus scanner does
/// with a new one for a moment. Waits, and says whether to try again.
///
/// `tries` starts at 0, or at [`TRIED`] when nobody shall wait: it was refused before, and is tried
/// again later.
pub(crate) fn refused_for_now(error: &io::Error, tries: &mut u32) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    let again = cfg!(windows)
        && *tries < TRIED
        && (error.kind() == ErrorKind::PermissionDenied
            || error.raw_os_error() == Some(SHARING_VIOLATION));
    if again {
        *tries += 1;
        std::thread::sleep(Duration::from_millis(30));
    }
    again
}

pub(crate) const TRIED: u32 = 8;

impl PreparedSave {
    pub fn commit(self) -> io::Result<()> {
        self.commit_with(0)
    }

    fn commit_with(self, mut tries: u32) -> io::Result<()> {
        let mut staged = self.staged;
        loop {
            match staged.persist(&self.path) {
                Ok(_) => {
                    #[cfg(test)]
                    tests::HELD.set(tests::HELD.get() || tests::HELD_ONCE_WRITTEN.get());
                    return Ok(());
                }
                Err(refusal) if refused_for_now(&refusal.error, &mut tries) => {
                    staged = refusal.file;
                }
                Err(refusal) => return Err(refusal.error),
            }
        }
    }

    /// Identify our file before publication, so a concurrent replacement can
    /// neither be overwritten nor mistaken for our checkpoint during cleanup.
    pub(crate) fn checkpoint_identity(&self, slot: Slot) -> io::Result<Unshown> {
        Ok(Unshown {
            path: self.path.clone(),
            slot,
            generation: Generation::of(&self.staged.as_file().metadata()?),
        })
    }

    /// Publish only when no newer document was saved in the meantime.
    pub fn commit_if_absent(self) -> io::Result<()> {
        self.staged
            .persist_noclobber(self.path)
            .map_err(|e| e.error)?;
        Ok(())
    }
}

/// Put a claimed queue back while it waits for something the relaunch
/// cannot do yet (Jellyfin re-authorization). Never replaces a newer save.
pub fn keep(config_dir: &Path, queue: &ResumeQueue) -> io::Result<()> {
    prepare(config_dir, queue)?.commit_if_absent()
}

pub fn prepare(config_dir: &Path, queue: &ResumeQueue) -> io::Result<PreparedSave> {
    prepare_in(config_dir, Slot::Shared, queue)
}

/// [`prepare`] for one of the documents.
pub fn prepare_in(config_dir: &Path, slot: Slot, queue: &ResumeQueue) -> io::Result<PreparedSave> {
    prepare_with(config_dir, slot, queue, None, Fingerprint::of)
}

/// [`prepare_in`], and the disk of the current file has `wait` to answer.
pub fn prepare_within(
    config_dir: &Path,
    slot: Slot,
    queue: &ResumeQueue,
    wait: Duration,
) -> io::Result<PreparedSave> {
    prepare_with(config_dir, slot, queue, Some(wait), Fingerprint::of)
}

/// [`prepare_in`], where `ask` asks for the current file, and its disk has `wait` to answer.
pub(crate) fn prepare_with(
    config_dir: &Path,
    slot: Slot,
    queue: &ResumeQueue,
    wait: Option<Duration>,
    ask: impl FnOnce(&Path) -> io::Result<Option<Fingerprint>> + Send + 'static,
) -> io::Result<PreparedSave> {
    prepare_and_sync(config_dir, slot, queue, wait, ask, File::sync_all)
}

pub(crate) fn prepare_and_sync(
    config_dir: &Path,
    slot: Slot,
    queue: &ResumeQueue,
    wait: Option<Duration>,
    ask: impl FnOnce(&Path) -> io::Result<Option<Fingerprint>> + Send + 'static,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<PreparedSave> {
    // Windows paths lose `..` before they reach a queue.
    let queue = if cfg!(windows) {
        Cow::Borrowed(queue)
    } else {
        queue.without_parent_steps(parent_steps::wait(cfg!(test)), parent_steps::folder)
    };
    let current = queue.current(slot, wait, ask)?;
    stage(config_dir, slot, &queue, current, sync)
}

/// Write the document of `queue` beside its place. `current` is what is known of its current file.
fn stage(
    config_dir: &Path,
    slot: Slot,
    queue: &ResumeQueue,
    current: Option<Current>,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<PreparedSave> {
    let path = state_path(config_dir, slot)?;
    let bytes = serde_json::to_vec(&queue.document(current))?;
    if bytes.len() > MAX_BYTES {
        return Err(ErrorKind::InvalidInput.into());
    }

    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.recursive(true).create(config_dir)?;
    // NamedTempFile creates a private file (0600 on Unix) on the same volume.
    let mut staged = tempfile::NamedTempFile::new_in(config_dir)?;
    staged.write_all(&bytes)?;
    sync(staged.as_file())?;
    Ok(PreparedSave { staged, path })
}

/// Take the queue and its document, also a malformed or stale one, which yields `None`. An error of
/// the disk leaves the document.
pub fn take(config_dir: &Path) -> io::Result<Option<ResumeQueue>> {
    let Some((document, stored)) = claim(config_dir)? else {
        return Ok(None);
    };
    let queue = stored.read()?;
    Ok(document.take_away()?.then_some(queue).flatten())
}

/// A document on disk whose queue this launch has not shown. **One rule for every shell:**
/// - it stays through a quit, a private session, a choice that opened nothing and a disk that is
///   silent or fails, and when the player ends in any other way;
/// - it is taken away when its queue is shown, before anything of it opens: a file that ends the
///   player is not opened again by the next launch;
/// - it goes when something else really opens outside of a private session, when History is cleared
///   or loses a row of it, and when resuming is switched off. What such a session opened is not that,
///   also when it is closed, ends or moves on after the session, and closing an empty window is not;
/// - a file that went to the Trash is taken out of it, and the rest stays.
///
/// Whoever takes it first has the queue, and nobody takes a document that was saved since.
#[derive(Clone, Debug, PartialEq)]
pub struct Unshown {
    path: PathBuf,
    slot: Slot,
    generation: Generation,
}

#[derive(Clone, Debug, PartialEq)]
struct Generation {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    file: (u64, u64),
}

impl Generation {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            file: (meta.dev(), meta.ino()),
        }
    }
}

/// How a document is named while it is removed.
const TAKEN: &str = ".queue-resume-taken-";
const SWEEP_EVERY: Duration = Duration::from_millis(500);
const SWEEP_TRIES: u32 = 120;

/// Remove what could not be removed when its queue was shown. One that was saved just now may be
/// on its way through another launch.
fn sweep_taken(config_dir: &Path) {
    let old = |path: &Path| {
        let saved = path.symlink_metadata().and_then(|meta| meta.modified());
        saved.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > SWEEP_AGE))
    };
    for entry in fs::read_dir(config_dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(TAKEN) && old(&entry.path()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

const SWEEP_AGE: Duration = Duration::from_secs(60 * 60);

/// The shared document, and what reads it: the media may be on a disk that does not answer, so a
/// worker does that.
pub fn claim(config_dir: &Path) -> io::Result<Option<(Unshown, WaitingQueue)>> {
    sweep_taken(config_dir);
    let found = unshown(config_dir, Slot::Shared, 0)?;
    if found.is_none() {
        let path = state_path(config_dir, Slot::Shared)?;
        if path.is_symlink() {
            fs::remove_file(path)?; // nobody follows it
        }
    }
    Ok(found)
}

fn unshown(
    config_dir: &Path,
    slot: Slot,
    tries: u32,
) -> io::Result<Option<(Unshown, WaitingQueue)>> {
    let Some(stored) = waiting_with(config_dir, slot, tries)? else {
        return Ok(None);
    };
    let document = Unshown {
        path: state_path(config_dir, slot)?,
        slot,
        generation: Generation::of(&stored.1),
    };
    Ok(Some((document, stored)))
}

/// The document at its place, for a launch that does not show it: another program may not even let it
/// be opened now.
#[must_use]
pub fn at_its_place(config_dir: &Path, slot: Slot) -> Option<Unshown> {
    let path = state_path(config_dir, slot).ok()?;
    let meta = path.symlink_metadata().ok().filter(fs::Metadata::is_file)?;
    Some(Unshown {
        path,
        slot,
        generation: Generation::of(&meta),
    })
}

/// Every document, for a launch that shows none of them.
#[must_use]
pub fn all_unshown(config_dir: &Path) -> Vec<Unshown> {
    let found = |slot| at_its_place(config_dir, slot);
    Slot::ALL.into_iter().filter_map(found).collect()
}

/// Take the rows of the local file `gone` out of one of the documents.
pub fn leave_out(config_dir: &Path, slot: Slot, gone: &Path) -> io::Result<()> {
    leave_all_out(config_dir, slot, &[gone.to_owned()], 0)
}

/// [`leave_out`] for several files at once. For `tries` see [`refused_for_now`].
pub(crate) fn leave_all_out(
    config_dir: &Path,
    slot: Slot,
    gone: &[PathBuf],
    tries: u32,
) -> io::Result<()> {
    if let Some((document, stored)) = unshown(config_dir, slot, tries)? {
        drop(stored); // Windows replaces no file that is open, also here
        document.without_files(gone, tries)?;
    }
    Ok(())
}

impl Unshown {
    /// Remove this document. False when another launch has it, or a newer one is at its place.
    pub fn take_away(&self) -> io::Result<bool> {
        self.take_away_with(0)
    }

    /// [`Self::take_away`]. For `tries` see [`refused_for_now`].
    pub(crate) fn take_away_with(&self, tries: u32) -> io::Result<bool> {
        self.take_away_by(
            |from, to| fs::rename(from, to),
            |path| fs::remove_file(path),
            tries,
        )
    }

    /// Whether it is the one of `slot`.
    #[must_use]
    pub fn is_in(&self, slot: Slot) -> bool {
        self.slot == slot
    }

    /// An error leaves the document at its place, for the next launch or another try.
    fn take_away_by(
        &self,
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
        mut remove: impl FnMut(&Path) -> io::Result<()> + Send + 'static,
        first: u32,
    ) -> io::Result<bool> {
        #[cfg(test)]
        tests::ask(first)?;
        let folder = self.path.parent().ok_or(ErrorKind::InvalidInput)?;
        // Two launches cannot both rename it.
        let taken = tempfile::Builder::new().prefix(TAKEN).tempfile_in(folder)?;
        let taken = taken.into_temp_path();
        let mut tries = first;
        loop {
            match rename(&self.path, &taken) {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                // On Windows also while another launch takes it: then it is gone the next time.
                Err(e) if refused_for_now(&e, &mut tries) => {}
                Err(e) => return Err(e),
            }
        }
        // On Windows a rename that is under way follows the file to its new name: another launch may
        // have taken it from this one at any step from here on.
        let found = match taken.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            found => found?,
        };
        if Generation::of(&found) != self.generation {
            // Saved since, and only a still newer one goes before it.
            let _ = taken.persist_noclobber(&self.path);
            return Ok(false);
        }
        let taken = match taken.keep() {
            Err(e) if e.error.kind() == ErrorKind::NotFound => return Ok(false),
            taken => taken.map_err(|e| e.error)?,
        };
        let mut tries = first;
        loop {
            match remove(&taken) {
                Ok(()) => return Ok(true),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                Err(e) if refused_for_now(&e, &mut tries) => {}
                Err(_) => break,
            }
        }
        // It is off its place, so this launch has the queue. Another program has the file open.
        // Whatever is left of it is swept by a later launch.
        let _ = std::thread::Builder::new()
            .name("queue-taken".into())
            .spawn(move || {
                for _ in 0..SWEEP_TRIES {
                    std::thread::sleep(SWEEP_EVERY);
                    match remove(&taken) {
                        Err(e) if e.kind() != ErrorKind::NotFound => {}
                        _ => return,
                    }
                }
            });
        Ok(true)
    }

    /// The local file `gone` is in the Trash: take its rows out, without asking the disk of the
    /// other files. `None` when the document went with it, as the queue stopped in that file.
    ///
    /// The document stays as old as it is: which one was saved last does not change ([`latest`]).
    pub fn without_file(&self, gone: &Path) -> io::Result<Option<Self>> {
        self.without_files(&[gone.to_owned()], 0)
    }

    /// [`Self::without_file`] for several files at once. For `tries` see [`refused_for_now`].
    pub(crate) fn without_files(&self, gone: &[PathBuf], tries: u32) -> io::Result<Option<Self>> {
        self.without_files_with(gone, tries, false)
    }

    pub(crate) fn without_checkpoint_files(
        &self,
        gone: &[PathBuf],
        tries: u32,
    ) -> io::Result<Option<Self>> {
        self.without_files_with(gone, tries, true)
    }

    fn without_files_with(
        &self,
        gone: &[PathBuf],
        tries: u32,
        keep_tail: bool,
    ) -> io::Result<Option<Self>> {
        let folder = self.path.parent().ok_or(ErrorKind::InvalidInput)?;
        let same = |generation| Self {
            path: self.path.clone(),
            slot: self.slot,
            generation,
        };
        let now = |stored: &WaitingQueue| Generation::of(&stored.1);
        let stored = waiting_with(folder, self.slot, tries)?;
        let Some(stored) = stored.filter(|it| now(it) == self.generation) else {
            return Ok(None); // it is not this one any more
        };
        let generation = now(&stored);
        let Some((queue, current)) = read_bytes(stored.0, &stored.1)?.and_then(|b| decode(&b))
        else {
            return Ok(Some(same(generation)));
        };
        let rows = queue.entries.len();
        let replaces_current = queue
            .current_path()
            .is_some_and(|path| gone.iter().any(|gone| same_name(path, gone)));
        let left = gone.iter().try_fold(queue, |queue, gone| {
            queue.without_file_with(gone, keep_tail)
        });
        let Some(queue) = left else {
            self.take_away_with(tries)?;
            return Ok(None);
        };
        if queue.entries.len() == rows {
            return Ok(Some(same(generation)));
        }
        let current = if replaces_current {
            // A checkpoint can select another row after deletion. It has never probed that file.
            queue
                .current_path()
                .map(|_| Current::Unknown(Unknown::NoAnswer))
        } else {
            current
        };
        let staged = stage(folder, self.slot, &queue, current, File::sync_all)?;
        if let Some(saved) = self.generation.modified {
            staged.staged.as_file().set_modified(saved)?;
        }
        staged.commit_with(tries)?;
        // Not opened: another program may have it open by now, and this launch has to know its own
        // document again.
        Ok(at_its_place(folder, self.slot))
    }
}

/// The queue that waits for its account or for Play, open to be read. It stays on disk: it may
/// wait longer than this process lives, and there is no moment without a copy.
pub struct WaitingQueue(File, fs::Metadata, Slot);

pub fn waiting(config_dir: &Path, slot: Slot) -> io::Result<Option<WaitingQueue>> {
    waiting_with(config_dir, slot, 0)
}

fn waiting_with(config_dir: &Path, slot: Slot, mut tries: u32) -> io::Result<Option<WaitingQueue>> {
    #[cfg(test)]
    tests::ask(tries)?;
    let path = state_path(config_dir, slot)?;
    loop {
        match open_regular(&path) {
            Ok(opened) => return Ok(opened.map(|(file, meta)| WaitingQueue(file, meta, slot))),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) if refused_for_now(&e, &mut tries) => {}
            Err(e) => return Err(e),
        }
    }
}

impl WaitingQueue {
    /// `None` for a document that nobody can use: it is damaged, or its current file is gone or
    /// another one. An error when the disk of that file cannot say so.
    pub fn read(self) -> io::Result<Option<ResumeQueue>> {
        match read_bytes(self.0, &self.1)? {
            Some(bytes) => parse(&bytes, self.2),
            None => Ok(None),
        }
    }
}

/// Whether this error of the current file says that it is not there. Any other one says only that
/// its disk cannot be asked now, or may not be connected, and the document stays for the next launch.
/// It may ask that disk once more.
fn says_gone(error: &io::Error, path: &Path) -> bool {
    if cfg!(windows) {
        let root = || {
            path.ancestors()
                .last()
                .is_some_and(|root| root.metadata().is_ok())
        };
        windows_says_gone(error.raw_os_error(), root)
    } else {
        matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
            && crate::drive::is_surely_there(path)
    }
}

/// By the number: the standard library calls a server that does not answer, a share that is not
/// there and a drive that is not connected "not found" as well.
fn windows_says_gone(code: Option<i32>, root_is_there: impl FnOnce() -> bool) -> bool {
    const FILE_NOT_FOUND: i32 = 2;
    const PATH_NOT_FOUND: i32 = 3;
    match code {
        Some(FILE_NOT_FOUND) => true,
        Some(PATH_NOT_FOUND) => root_is_there(), // or the whole drive is away
        _ => false,
    }
}

fn read_bytes(file: File, meta: &fs::Metadata) -> io::Result<Option<Vec<u8>>> {
    if meta.len() > MAX_BYTES as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn parse(bytes: &[u8], slot: Slot) -> io::Result<Option<ResumeQueue>> {
    parse_with(bytes, slot, Fingerprint::of)
}

/// `ask` asks for the current file, and may take as long as its disk does.
fn parse_with(
    bytes: &[u8],
    slot: Slot,
    ask: impl FnOnce(&Path) -> io::Result<Option<Fingerprint>>,
) -> io::Result<Option<ResumeQueue>> {
    let Some((queue, current)) = decode(bytes) else {
        return Ok(None);
    };
    if queue.check(slot).is_err() {
        return Ok(None);
    }
    let Some(file) = queue.current_path() else {
        return Ok(current.is_none().then_some(queue));
    };
    match ask(file) {
        Ok(found) => {
            let same = match (found, current) {
                (Some(found), Some(Current::Seen(then))) => found.is_still(&then),
                (Some(_), Some(Current::Unknown(_))) => true,
                _ => false,
            };
            Ok(same.then_some(queue))
        }
        Err(error) if says_gone(&error, file) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The queue of a document, and what was known of its current file. Asks no disk.
fn decode(bytes: &[u8]) -> Option<(ResumeQueue, Option<Current>)> {
    if bytes.len() > MAX_BYTES || !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    decode_document(serde_json::from_slice(bytes).ok()?)
}

fn decode_document(doc: Document) -> Option<(ResumeQueue, Option<Current>)> {
    let queue = ResumeQueue {
        entries: doc.paths.into_owned(),
        index: doc.index,
        position: doc.position,
        playback: doc.playback,
    };
    (doc.version == queue.version()).then_some((queue, doc.current))
}

/// Which document was written last. What cannot be looked at is not there.
pub fn latest(config_dir: &Path) -> Option<Slot> {
    let written = |slot: &Slot| {
        let meta = state_path(config_dir, *slot).ok()?.symlink_metadata();
        meta.ok()?.modified().ok()
    };
    // `max_by_key` takes the last of equals.
    let slots = Slot::ALL.iter().rev().copied();
    slots
        .filter_map(|slot| Some((slot, written(&slot)?)))
        .max_by_key(|(_, time)| *time)
        .map(|(slot, _)| slot)
}

/// Discard every document but the one in `keep`.
pub fn clear_others(config_dir: &Path, keep: Slot) -> io::Result<()> {
    let others = Slot::ALL.into_iter().filter(|slot| *slot != keep);
    others
        .map(|slot| clear_in(config_dir, slot))
        .fold(Ok(()), Result::and)
}

/// Discard the pending queue, if any, without opening it.
pub fn clear(config_dir: &Path) -> io::Result<()> {
    clear_in(config_dir, Slot::Shared)
}

/// [`clear`] for one of the documents.
pub fn clear_in(config_dir: &Path, slot: Slot) -> io::Result<()> {
    clear_with(config_dir, slot, 0)
}

/// [`clear_in`]. For `tries` see [`refused_for_now`].
pub(crate) fn clear_with(config_dir: &Path, slot: Slot, mut tries: u32) -> io::Result<()> {
    let path = state_path(config_dir, slot)?;
    #[cfg(test)]
    if path.exists() {
        tests::ask(tries)?;
    }
    loop {
        match fs::remove_file(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) if refused_for_now(&e, &mut tries) => {}
            result => return result,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{Value, json};

    thread_local! {
        /// Another program has the document open, and Windows lets nobody remove it.
        pub(crate) static HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// It opens the next one as soon as that is written.
        pub(crate) static HELD_ONCE_WRITTEN: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// How often Windows would have waited for it.
        pub(crate) static WAITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The refusal of a document that is held, once every try is used up.
    pub(super) fn ask(tries: u32) -> io::Result<()> {
        if !HELD.get() {
            return Ok(());
        }
        WAITS.set(WAITS.get() + TRIED - tries);
        Err(ErrorKind::PermissionDenied.into())
    }

    fn fixture(root: &Path) -> ResumeQueue {
        let current = root.join("track.flac");
        fs::write(&current, b"original").unwrap();
        ResumeQueue {
            entries: vec![Entry::Local(current)],
            index: 0,
            position: 12.25,
            playback: None,
        }
    }

    fn read_document(config: &Path) -> Value {
        serde_json::from_slice(&fs::read(config.join(STATE)).unwrap()).unwrap()
    }

    #[test]
    fn restores_the_exact_occurrence_and_both_play_next_insertions_once() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        let mut paths: Vec<_> = (1..=48)
            .map(|n| root.path().join(format!("Track {n}.flac")))
            .collect();
        paths[26] = paths[3].clone();
        fs::write(&paths[26], b"now playing").unwrap();
        let mut queue = ResumeQueue {
            entries: paths.into_iter().map(Entry::Local).collect(),
            index: 26,
            position: 77.0,
            playback: None,
        };
        save(&config, &queue).unwrap();
        assert_eq!(take(&config).unwrap(), Some(queue.clone()));

        let first = root.path().join("Encore ♫.FLAC");
        let second = root.path().join("Live.mkv");
        queue.entries.splice(
            27..27,
            [Entry::Local(first.clone()), Entry::Local(second.clone())],
        );
        save(&config, &queue).unwrap();
        let restored = take(&config).unwrap().expect("saved queue");
        assert_eq!(restored, queue);
        assert_eq!(restored.entries[restored.index + 1], Entry::Local(first));
        assert_eq!(restored.entries[restored.index + 2], Entry::Local(second));
        assert_eq!(take(&config).unwrap(), None);
    }

    #[test]
    fn relaunch_keeps_shuffle_traversal_and_two_play_next_edits_by_occurrence() {
        use crate::playlist::QueueInsertMode;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("now.wav");
        fs::write(&path, b"media").unwrap();
        let current = PlaylistItem::Local(path.clone());
        let item = |n| PlaylistItem::Local(dir.path().join(format!("song-{n}.wav")));
        let mut items: Vec<_> = (0..12).map(item).collect();
        items[1] = current.clone();
        items[6] = current.clone();
        let mut list = Playlist::from_items(items, None, false);
        list.set_current_index(6);
        list.set_repeat(RepeatMode::All);
        list.set_auto_advance(false);
        list.set_shuffle(true);
        assert!(list.play_next(11));
        list.queue_insert(Some(&path), None, vec![item(42)], QueueInsertMode::PlayNext);
        let queue = ResumeQueue::capture(&list, 77.0).unwrap();
        save(dir.path(), &queue).unwrap();
        let mut restored = Playlist::default();
        assert!(take(dir.path()).unwrap().unwrap().restore(&mut restored));
        assert_eq!(restored.items(), list.items());
        assert_eq!(restored.current_index(), Some(6));
        assert_eq!(restored.repeat(), RepeatMode::All);
        assert!(!restored.auto_advance());
        assert!(restored.shuffle());
        assert_eq!(restored.shuffled_order(), list.shuffled_order());
        assert_eq!(restored.next(), Some(item(42)));
        assert_eq!(restored.next(), Some(item(11)));
        assert_eq!(restored.prev(), Some(item(42)));
        assert_eq!(restored.prev(), Some(current));
        assert_eq!(restored.current_index(), Some(6));

        for order in [json!([0]), json!(vec![0; 13]), json!(vec![13; 13])] {
            save(dir.path(), &queue).unwrap();
            let mut doc = read_document(dir.path());
            doc["playback"]["order"] = order;
            fs::write(dir.path().join(STATE), doc.to_string()).unwrap();
            assert_eq!(take(dir.path()).unwrap(), None);
        }
    }

    #[test]
    fn the_music_lane_survives_and_a_film_queue_keeps_the_original_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.flac");
        fs::write(&path, b"media").unwrap();
        let song = PlaylistItem::Local(path);
        let list = Playlist::from_items(vec![song.clone()], Some(&song), false);
        let queue = ResumeQueue::capture(&list, 5.0).unwrap();

        save(dir.path(), &queue).unwrap();
        assert_eq!(read_document(dir.path())["playback"].get("lane"), None);
        assert_eq!(take(dir.path()).unwrap().unwrap().lane(), MediaLane::Video);

        save(dir.path(), &queue.in_lane(MediaLane::Music)).unwrap();
        assert_eq!(read_document(dir.path())["playback"]["lane"], "music");
        assert_eq!(take(dir.path()).unwrap().unwrap().lane(), MediaLane::Music);
    }

    fn mixed(root: &Path, page: &str) -> Playlist {
        let current = PlaylistItem::Local(root.join("now.wav"));
        fs::write(root.join("now.wav"), b"media").unwrap();
        let video = PlaylistItem::Url(page.to_owned());
        let mut list = Playlist::from_items(
            vec![current.clone(), video.clone(), current, video],
            None,
            false,
        );
        list.set_current_index(2);
        list
    }

    #[test]
    fn mixed_shuffle_restores_each_play_next_occurrence_by_index() {
        use crate::playlist::QueueInsertMode;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let page = "https://www.youtube.com/watch?v=SameVideo01";
        let mut list = mixed(root, page);
        list.set_repeat(RepeatMode::All);
        list.set_auto_advance(false);
        list.set_shuffle(true);
        let local = PlaylistItem::Local(root.join("next.wav"));
        let video = PlaylistItem::Url("https://www.youtube.com/watch?v=OtherVid_-2".into());
        for item in [&local, &video] {
            assert_eq!(
                list.queue_insert(
                    Some(&root.join("now.wav")),
                    None,
                    vec![item.clone()],
                    QueueInsertMode::PlayNext
                ),
                Some(1)
            );
        }
        let queue = ResumeQueue::capture(&list, 77.25).unwrap();
        save(root, &queue).unwrap();
        let doc = read_document(root);
        assert_eq!(doc["version"], 2);
        assert_eq!(doc["paths"][1], json!({"youtube_id": "SameVideo01"}));
        assert_eq!(doc["paths"][3], json!({"youtube_id": "OtherVid_-2"}));
        let mut restored = Playlist::default();
        let claimed = take(root).unwrap().unwrap();
        assert_eq!(claimed.position, 77.25);
        assert!(claimed.restore(&mut restored));
        assert_eq!(restored.items(), list.items());
        assert_eq!(restored.current_index(), Some(2));
        assert_eq!(restored.repeat(), RepeatMode::All);
        assert!(!restored.auto_advance());
        assert_eq!(restored.shuffled_order(), list.shuffled_order());
        assert_eq!(restored.next(), Some(video));
        assert_eq!(restored.next(), Some(local));
        assert_eq!(take(root).unwrap(), None);
    }

    #[test]
    fn mixed_capture_rejects_an_unsafe_row_instead_of_substituting() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let good = "https://www.youtube.com/watch?v=SameVideo01";
        let mut list = mixed(root, good);
        assert!(ResumeQueue::capture(&list, 77.0).is_some());
        // At a page only that slot takes it: a version that reads the shared one would drop it.
        list.set_current_index(3);
        let page = ResumeQueue::capture(&list, 77.0).unwrap();
        assert_eq!(page.slot(), Slot::YouTube);
        for slot in [Slot::Shared, Slot::Jellyfin] {
            assert!(prepare_in(root, slot, &page).is_err());
        }

        for address in [
            "https://user:pass@www.youtube.com/watch?v=SameVideo01",
            "https://www.youtube.com.evil.test/watch?v=SameVideo01",
            "https://fake.youtube.com/watch?v=SameVideo01",
            "https://www.youtube.com:8844/watch?v=SameVideo01",
            "https://www.youtube.com/watch?v=SameVideo01&v=OtherVid_-2",
            "https://www.youtube.com/watch?v=SameVideo01&%76=OtherVid_-2",
            "https://www.youtube.com/playlist?list=SameVideo01",
            "https://youtu.be/SameVideo01/extra",
            "https://youtu.be/SameVideo01?v=OtherVid_-2",
            "https://www.youtube.com/watch?v=invalid",
            "https://r1.googlevideo.com/videoplayback?sig=secret",
            "https://example.org/file.mp4?X-Amz-Signature=secret",
            "https://user:pass@example.org/video.mp4",
            "https://example.org/video.mp4?token=secret",
            "https://example.org/watch",
            "okpverified://handoff/file.mp4",
            "okpjellyfin://session/file.mp4",
            "https://example.org/Videos/item/stream?api_key=private",
            "file:///music/song.mp3",
        ] {
            let list = mixed(root, address);
            assert!(ResumeQueue::capture(&list, 77.0).is_none(), "{address}");
        }
    }

    #[test]
    fn a_queue_at_a_youtube_page_keeps_only_ids_whatever_the_address_had() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for address in [
            "https://www.youtube.com/watch?v=SameVideo01&pp=ygUEc2VhcmNo&ab_channel=Some%20One",
            "https://www.youtube.com/watch?list=PL123&index=4&v=SameVideo01&signature=secret",
            "https://youtu.be/SameVideo01?si=secret&t=30",
            "https://www.youtube.com/watch?v=SameVideo01&unknown#token=secret",
            "https://www.youtube.com/shorts/SameVideo01?feature=share",
            "https://www.youtube.com/live/SameVideo01",
        ] {
            let mut list = mixed(root, address);
            list.set_current_index(1);
            let queue = ResumeQueue::capture(&list, 77.25).unwrap();
            assert!(queue.current_waits() && !queue.current_is_jellyfin());
            prepare_in(root, queue.slot(), &queue)
                .unwrap()
                .commit()
                .unwrap();
            let text = fs::read_to_string(root.join(YOUTUBE_STATE)).unwrap();
            assert!(
                !text.contains("secret") && !text.contains("PL123"),
                "{text}"
            );
            assert!(!root.join(STATE).exists());

            // Reading does not take it away.
            for _ in 0..2 {
                let stored = waiting(root, Slot::YouTube).unwrap().unwrap();
                let queue = stored.read().unwrap().unwrap();
                assert_eq!((queue.position, queue.index), (77.25, 1));
                assert!(
                    queue.current_source(&[]).is_none(),
                    "nothing opens by itself"
                );
                let mut restored = Playlist::default();
                assert!(queue.restore_rows(&mut restored, Vec::new()));
                let page = "https://www.youtube.com/watch?v=SameVideo01";
                assert_eq!(restored.current(), Some(&PlaylistItem::Url(page.into())));
                assert_eq!(restored.len(), list.len());
            }
        }
    }

    #[test]
    fn of_several_documents_the_last_one_written_is_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(latest(root), None);
        let write = |slot: Slot, age: u64| {
            let path = state_path(root, slot).unwrap();
            fs::write(&path, b"{}").unwrap();
            let time = SystemTime::now() - Duration::from_secs(age);
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        for last in Slot::ALL {
            for slot in Slot::ALL {
                write(slot, if slot == last { 10 } else { 20 });
            }
            assert_eq!(latest(root), Some(last));
        }
        clear_others(root, Slot::Jellyfin).unwrap();
        let left: Vec<_> = Slot::ALL
            .into_iter()
            .filter(|slot| state_path(root, *slot).unwrap().exists())
            .collect();
        assert_eq!(left, [Slot::Jellyfin]);
    }

    #[test]
    fn mixed_state_rejects_a_forged_id_foreign_metadata_or_a_changed_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = root.join(STATE);
        let list = mixed(
            root,
            "https://music.youtube.com/watch?list=PL123&v=SameVideo01",
        );
        save(root, &ResumeQueue::capture(&list, 77.0).unwrap()).unwrap();
        let doc = read_document(root);
        assert!(!doc.to_string().contains("PL123"));
        for row in [
            json!({"youtube_id": "SameVideo01&token=secret"}),
            json!({"youtube_id": "SameVideo01#secret"}),
            json!({"youtube_id": "SameVideo0/"}),
            json!({"youtube_id": "SameVideo0"}),
            json!({"youtube_id": "https://youtu.be/SameVideo01"}),
            json!({"youtube_id": "SameVideo01", "profile": "other"}),
            json!({"youtube_id": "SameVideo01", "headers": {"Cookie": "secret"}}),
            json!({"youtube_id": "SameVideo01", "path": "fallback.wav"}),
            json!({"jellyfin": "other"}),
            json!(["SameVideo01"]),
            json!("https://www.youtube.com/watch?v=SameVideo01"),
            json!("SameVideo01"),
            json!(root.join("..").join("escape.mp4")),
        ] {
            let mut bad = doc.clone();
            bad["paths"][1] = row.clone();
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(root).unwrap(), None, "{row}");
            assert!(!state.exists());
        }
        for (key, value) in [
            ("version", json!(1)),
            ("index", json!(1)),
            ("index", json!(3)),
            ("playback", Value::Null),
            (
                "playback",
                json!({"repeat": "all", "auto_advance": true, "order": [1,2,2,3]}),
            ),
        ] {
            let mut bad = doc.clone();
            bad[key] = value;
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(root).unwrap(), None, "{key}");
        }
        fs::write(&state, doc.to_string()).unwrap();
        fs::write(root.join("now.wav"), b"replacement").unwrap();
        assert_eq!(take(root).unwrap(), None);
    }

    #[test]
    fn save_replaces_only_the_pending_queue_and_clear_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        assert_eq!(take(&config).unwrap(), None);
        clear(&config).unwrap();
        assert!(!config.exists());

        let mut queue = fixture(root.path());
        fs::create_dir(&config).unwrap();
        let neighbors = ["settings.json", "history.json", "playlists.json"];
        for name in neighbors {
            fs::write(config.join(name), b"independent").unwrap();
        }
        save(&config, &queue).unwrap();
        let path = config.join(STATE);
        let mut first = File::open(&path).unwrap();
        let original = fs::read(&path).unwrap();
        queue.position = 0.0;
        if cfg!(windows) {
            // Nobody replaces an open file there. The save waits until it is let go.
            let reader = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                drop(first);
            });
            save(&config, &queue).unwrap();
            reader.join().unwrap();
        } else {
            save(&config, &queue).unwrap();
            let mut still_open = Vec::new();
            first.read_to_end(&mut still_open).unwrap();
            assert_eq!(still_open, original);
        }
        let doc = read_document(&config);
        assert_eq!(doc.as_object().unwrap().len(), 5);
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["paths"], json!([root.path().join("track.flac")]));
        assert_eq!(doc["index"], 0);
        assert_eq!(doc["position"], 0.0);
        assert!(doc["current"].is_object());
        assert_eq!(take(&config).unwrap(), Some(queue.clone()));

        save(&config, &queue).unwrap();
        clear(&config).unwrap();
        clear(&config).unwrap();
        assert_eq!(take(&config).unwrap(), None);
        assert_eq!(fs::read_dir(&config).unwrap().count(), neighbors.len());
        for name in neighbors {
            assert_eq!(fs::read(config.join(name)).unwrap(), b"independent");
        }
    }

    #[test]
    fn concurrent_launches_cannot_restore_the_same_save_twice() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let start = std::sync::Barrier::new(8);
        let results = std::thread::scope(|scope| {
            let launches: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        take(config).unwrap()
                    })
                })
                .collect();
            launches
                .into_iter()
                .filter_map(|launch| launch.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(results, [queue]);
    }

    #[cfg(unix)]
    fn local_paths(queue: &ResumeQueue) -> Vec<&Path> {
        queue
            .entries
            .iter()
            .map(|entry| entry.local_path().unwrap())
            .collect()
    }

    #[test]
    #[cfg(unix)]
    fn rows_named_through_the_folder_above_come_back_as_the_files_they_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("lists")).unwrap();
        fs::create_dir_all(root.join("disk/films")).unwrap();
        std::os::unix::fs::symlink(root.join("disk/films"), root.join("link")).unwrap();
        // The text of `link/../film.mkv` names this other file.
        fs::write(root.join("film.mkv"), b"another film").unwrap();
        fs::write(root.join("disk/film.mkv"), b"media").unwrap();
        let mut queue = fixture(&root);
        queue.entries = [
            "lists/../Album/01.flac",
            "link/../film.mkv",
            "gone/../Album/02.flac",
            "plain.mkv",
            "lists/../Album/01.flac",
        ]
        .map(|name| Entry::Local(root.join(name)))
        .to_vec();
        queue.index = 1;

        save(&root, &queue).unwrap();
        let restored = take(&root).unwrap().expect("the saved queue");
        assert_eq!(
            local_paths(&restored),
            [
                "Album/01.flac",
                "disk/film.mkv",
                "Album/02.flac",
                "plain.mkv",
                "Album/01.flac"
            ]
            .map(|name| root.join(name))
        );
        assert_eq!((restored.index, restored.position), (1, 12.25));
    }

    #[test]
    #[cfg(unix)]
    fn a_current_row_in_an_unreachable_folder_is_never_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = fixture(dir.path());
        // The file the text names exists, but this path does not open it.
        queue.entries[0] = Entry::Local(dir.path().join("gone/../track.flac"));
        assert!(save(dir.path(), &queue).is_err());
        assert!(!dir.path().join(STATE).exists());
    }

    #[test]
    #[cfg(unix)]
    fn a_long_queue_asks_once_per_folder() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let queue = ResumeQueue {
            entries: (0..MAX_ENTRIES)
                .map(|n| format!("/m/lists/{}/../Album/{n}.flac", n % 3).into())
                .map(Entry::Local)
                .collect(),
            index: 7,
            position: 0.0,
            playback: None,
        };
        let named = queue.without_parent_steps(Duration::from_secs(60), move |steps| {
            count.fetch_add(1, Ordering::SeqCst);
            Some(parent_steps::as_written(steps))
        });
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert_eq!(named.entries.len(), MAX_ENTRIES);
        assert_eq!(
            named.entries[9_999].local_path(),
            Some(Path::new("/m/lists/Album/9999.flac"))
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_folder_that_never_answers_does_not_hold_or_lose_the_queue() {
        let queue = ResumeQueue {
            entries: ["/m/a/../1.flac", "/dead/a/../2.flac", "/m/3.flac"]
                .map(|path| Entry::Local(path.into()))
                .to_vec(),
            index: 0,
            position: 0.0,
            playback: None,
        };
        let (release, held) = std::sync::mpsc::channel::<()>();
        let named = queue.without_parent_steps(Duration::from_millis(20), move |steps| {
            if steps.starts_with("/dead") {
                let _ = held.recv();
                return None;
            }
            Some(parent_steps::as_written(steps))
        });
        assert_eq!(
            local_paths(&named),
            ["/m/1.flac", "/dead/2.flac", "/m/3.flac"].map(Path::new)
        );
        drop(release);
    }

    #[test]
    fn a_stored_row_with_a_parent_step_rejects_the_whole_document() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let mut queue = fixture(config);
        save(config, &queue).unwrap();
        let mut doc = read_document(config);
        queue
            .entries
            .push(Entry::Local(config.join("..").join("outside.mp4")));
        doc["paths"] = json!(queue.entries);
        fs::write(config.join(STATE), doc.to_string()).unwrap();
        assert_eq!(take(config).unwrap(), None);
    }

    #[test]
    fn one_unsafe_row_rejects_the_whole_queue_on_save_and_take() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let mut doc = read_document(config);
        clear(config).unwrap();
        for bad in [
            PathBuf::from("relative.mp3"),
            // A list of the viewer may name a share on Windows.
            PathBuf::from(if cfg!(windows) {
                "//?/C:/song.mp3"
            } else {
                "//server/share/song.mp3"
            }),
            PathBuf::from("file:///music/song.flac"),
            PathBuf::from("https://cdn.example/song.mp3"),
            PathBuf::from("okpjellyfin://session/song.mp3"),
            PathBuf::from("okpverified://handoff/song.mp3"),
            PathBuf::from("edl://song.mp3"),
            PathBuf::from("/dev/fd/song.mp3"),
            config.join("https://cdn.example/song.mp3"),
            config.join("TOKEN=private.mp3"),
            config.join("bad\0name.wav"),
            config.join("line\nbreak.mp4"),
            config.join("nested.m3u8"),
            config.join("playlist.cue"),
            config.join("captions.srt"),
            config.join("._track.flac"),
            config.join("poster.jpg"),
            config.join(format!("{}.mp3", "a".repeat(MAX_PATH_BYTES))),
        ] {
            let mut mixed = queue.clone();
            mixed.entries.push(Entry::Local(bad.clone()));
            assert_eq!(
                save(config, &mixed).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(!config.join(STATE).exists(), "{bad:?}");
            doc["paths"] = json!(mixed.entries);
            fs::write(config.join(STATE), doc.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "{bad:?}");
            assert!(!config.join(STATE).exists());
        }
    }

    #[test]
    fn invalid_input_cannot_replace_a_good_save() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let mut bad = queue.clone();
        for position in [
            -0.01,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            MAX_SECONDS,
        ] {
            bad.position = position;
            assert!(save(config, &bad).is_err());
        }
        bad.position = queue.position;
        bad.index = bad.entries.len();
        assert!(save(config, &bad).is_err());
        bad.index = 0;
        bad.entries.clear();
        assert!(save(config, &bad).is_err());
        assert_eq!(take(config).unwrap(), Some(queue));
    }

    #[test]
    fn corrupt_documents_and_foreign_metadata_are_consumed_without_resuming() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let state = config.join(STATE);
        save(config, &fixture(config)).unwrap();
        let doc = read_document(config);
        for (key, value) in [
            ("version", json!(MIXED_VERSION)),
            ("paths", json!([])),
            ("index", json!(1)),
            ("position", json!(-0.1)),
            ("position", json!(MAX_SECONDS)),
            ("current", Value::Null),
            ("headers", json!({"Authorization": "private"})),
        ] {
            let mut bad = doc.clone();
            bad[key] = value;
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "{key}");
            assert!(!state.exists());
        }
        let array = json!([LOCAL_VERSION, doc["paths"], 0, 1.0, doc["current"]]);
        for bytes in [
            vec![],
            b"{".to_vec(),
            vec![0xff],
            array.to_string().into_bytes(),
        ] {
            fs::write(&state, bytes).unwrap();
            assert_eq!(take(config).unwrap(), None);
            assert!(!state.exists());
        }
    }

    #[test]
    fn document_and_entry_limits_apply_in_both_directions() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let state = config.join(STATE);
        let mut queue = fixture(config);
        save(config, &queue).unwrap();
        let mut doc = read_document(config);
        let mut padded = fs::read(&state).unwrap();
        padded.resize(MAX_BYTES + 1, b' ');
        fs::write(&state, padded).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!state.exists());

        queue.entries.resize(MAX_ENTRIES, queue.entries[0].clone());
        save(config, &queue).unwrap();
        assert_eq!(take(config).unwrap(), Some(queue.clone()));
        queue.entries.push(queue.entries[0].clone());
        assert!(save(config, &queue).is_err());
        doc["paths"] = json!(queue.entries);
        let oversized = doc.to_string();
        assert!(oversized.len() < MAX_BYTES);
        fs::write(&state, oversized).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!state.exists());

        queue.entries.truncate(1);
        let long = config.join(format!("{}.flac", "x".repeat(1024)));
        // Raw paths fit, but JSON delimiters alone put the document over budget.
        let count =
            (MAX_BYTES - queue.current_path().unwrap().as_os_str().len()) / long.as_os_str().len();
        queue.entries.resize(count + 1, Entry::Local(long));
        assert!(save(config, &queue).is_err());
        assert!(!state.exists());
    }

    #[test]
    fn a_missing_current_file_never_falls_back_to_another_row_or_reappears() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let mut queue = fixture(config);
        let next = config.join("next.mp3");
        fs::write(&next, b"next").unwrap();
        queue.entries.push(Entry::Local(next));
        save(config, &queue).unwrap();
        let offline = config.join("away.flac");
        fs::rename(queue.current_path().unwrap(), &offline).unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(save(config, &queue).is_err());
        fs::rename(&offline, queue.current_path().unwrap()).unwrap();
        assert_eq!(take(config).unwrap(), None);
        fs::remove_file(queue.current_path().unwrap()).unwrap();
        fs::create_dir(queue.current_path().unwrap()).unwrap();
        assert!(save(config, &queue).is_err());
    }

    #[test]
    fn changed_current_file_invalidates_the_saved_position() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        fs::write(queue.current_path().unwrap(), b"edited in place").unwrap();
        assert_eq!(take(config).unwrap(), None);
        assert!(!config.join(STATE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_with_identical_size_and_mtime_is_still_a_different_file() {
        use std::os::unix::fs::MetadataExt;
        use std::time::Instant;
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let queue = fixture(config);
        let current = queue.current_path().unwrap();
        let mtime = current.metadata().unwrap().modified().unwrap();
        save(config, &queue).unwrap();
        let replacement = config.join("replacement.flac");
        let changed = |meta: fs::Metadata| (meta.ctime(), meta.ctime_nsec());
        let before = changed(current.metadata().unwrap());
        // That time moves on in steps of up to 10 ms.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            fs::write(&replacement, b"replaced").unwrap();
            let file = File::options().write(true).open(&replacement).unwrap();
            file.set_modified(mtime).unwrap();
            if changed(file.metadata().unwrap()) != before {
                break;
            }
            assert!(Instant::now() < deadline, "the clock of the disk stands");
            std::thread::sleep(Duration::from_millis(1));
        }
        let (new, old) = (replacement.metadata().unwrap(), current.metadata().unwrap());
        assert_eq!(new.len(), old.len());
        assert_eq!(new.modified().unwrap(), mtime);
        fs::rename(replacement, current).unwrap();
        assert_eq!(take(config).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn state_is_private_and_no_operation_follows_a_state_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("profile");
        let state = config.join(STATE);
        let other = root.path().join("other.json");
        let mut queue = fixture(root.path());
        save(&config, &queue).unwrap();
        assert_eq!(
            config.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            state.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::rename(&state, &other).unwrap();
        let original = fs::read(&other).unwrap();

        symlink(&other, &state).unwrap();
        assert_eq!(take(&config).unwrap(), None);
        assert!(!state.is_symlink());
        symlink(&other, &state).unwrap();
        clear(&config).unwrap();
        assert!(!state.is_symlink());
        symlink(&other, &state).unwrap();
        queue.position = 99.0;
        save(&config, &queue).unwrap();
        assert!(!state.is_symlink());
        assert_eq!(take(&config).unwrap(), Some(queue));
        assert_eq!(fs::read(other).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_and_symlinked_current_files_are_never_substituted() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let mut queue = fixture(config);
        queue.entries.push(Entry::Local(
            config.join(std::ffi::OsStr::from_bytes(b"\xff.mp3")),
        ));
        assert!(save(config, &queue).is_err());
        let alias = config.join("alias.mp3");
        symlink(queue.current_path().unwrap(), &alias).unwrap();
        queue.entries = vec![Entry::Local(alias)];
        assert!(save(config, &queue).is_err());
        assert_eq!(take(config).unwrap(), None);
    }

    #[test]
    fn network_rows_strip_smb_credentials_and_reject_auth_tokens_and_headers() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let state = config.join(STATE);
        let smb_with_creds = PlaylistItem::Url(
            "smb://mediauser:top-secret-pass@nas.example:445/share/movie.mkv".into(),
        );
        let http_clean = PlaylistItem::Url("https://media.example.org/streams/clip.mp4".into());
        let mut list = Playlist::from_items(
            vec![smb_with_creds, http_clean.clone()],
            Some(&http_clean),
            false,
        );
        list.set_current_index(0);
        let queue = ResumeQueue::capture(&list, 77.0).unwrap();
        save(config, &queue).unwrap();
        let raw = fs::read_to_string(&state).unwrap();
        for secret in ["mediauser", "top-secret-pass", "@"] {
            assert!(!raw.contains(secret), "leaked {secret} in {raw}");
        }
        let doc = read_document(config);
        assert_eq!(doc["version"], NETWORK_VERSION);
        assert!(doc.get("current").is_none());
        assert_eq!(
            doc["paths"][0],
            json!({"smb": "smb://nas.example:445/share/movie.mkv"})
        );
        assert_eq!(
            doc["paths"][1],
            json!({"http": "https://media.example.org/streams/clip.mp4"})
        );
        let restored = take(config).unwrap().expect("network queue");
        assert_eq!(restored, queue);
        assert_eq!(
            restored.current_source(&[]),
            Some(PlaylistItem::Url(
                "smb://nas.example:445/share/movie.mkv".into()
            ))
        );

        // Tampered network rows carrying credentials, tokens, headers, or a
        // forged local fingerprint must be rejected and consumed.
        for bad_row in [
            json!({"smb": "smb://user:pass@nas.example/share/movie.mkv"}),
            json!({"smb": "smb://nas.example/share/../escape.mkv"}),
            json!({"smb": "smb://nas.example/share/movie.mkv?token=secret"}),
            json!({"smb": "smb://nas.example/share/movie.mkv", "password": "secret"}),
            json!({"http": "https://user:pass@media.example.org/clip.mp4"}),
            json!({"http": "https://media.example.org/clip.mp4?token=secret"}),
            json!({"http": "https://media.example.org/clip.mp4?X-Amz-Signature=sig"}),
            json!({"http": "https://media.example.org/clip.mp4#token=secret"}),
            json!({"http": "https://r1.googlevideo.com/videoplayback.mp4"}),
            json!({"http": "https://media.example.org/clip.mp4", "headers": {"Authorization": "Bearer x"}}),
            json!({"jellyfin": {"profile": "short", "item": Uuid::new_v4(), "edition": "cut"}}),
            json!({"jellyfin": {"profile": "a".repeat(64), "item": Uuid::nil(), "edition": "cut"}}),
            json!({"jellyfin": {"profile": "a".repeat(64), "item": Uuid::new_v4(), "edition": "cut", "token": "secret"}}),
        ] {
            let mut bad = doc.clone();
            bad["paths"][0] = bad_row.clone();
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "{bad_row}");
            assert!(!state.exists());
        }
    }

    #[test]
    fn percent_encoded_credential_keys_are_rejected_on_capture_and_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let state = config.join(STATE);
        let encoded = [
            "https://media.example.org/clip.mp4?api%5Fkey=abc",
            "https://media.example.org/clip.mp4?%74oken=abc",
            "https://media.example.org/clip.mp4?%54OKEN=abc",
            "https://media.example.org/clip.mp4?Api%5fKey=abc",
            "https://media.example.org/clip.mp4?api%255Fkey=abc",
            "https://media.example.org/clip.mp4?x%2Damz%2Dsignature=abc",
            "https://media.example.org/clip.mp4?quality=hd&%73ig=abc",
        ];
        let current = PlaylistItem::Url("https://media.example.org/current.mp4".into());
        for url in encoded {
            let row = PlaylistItem::Url(url.into());
            let mut list = Playlist::from_items(vec![current.clone(), row], Some(&current), false);
            list.set_current_index(0);
            assert_eq!(ResumeQueue::capture(&list, 5.0), None, "captured {url}");
        }

        // An ordinary encoded key or value still persists.
        let plain =
            PlaylistItem::Url("https://media.example.org/clip.mp4?file%20name=a%20b".into());
        let mut list = Playlist::from_items(vec![current.clone(), plain], Some(&current), false);
        list.set_current_index(0);
        let queue = ResumeQueue::capture(&list, 5.0).expect("plain query");
        save(config, &queue).unwrap();
        let doc = read_document(config);
        for url in encoded {
            let mut bad = doc.clone();
            bad["paths"][1] = json!({ "http": url });
            fs::write(&state, bad.to_string()).unwrap();
            assert_eq!(take(config).unwrap(), None, "loaded {url}");
            assert!(!state.exists());
        }
        let mut bad = doc.clone();
        bad["paths"][1] = json!({"smb": "smb://nas.example/share/%74oken=abc.mkv"});
        fs::write(&state, bad.to_string()).unwrap();
        assert_eq!(take(config).unwrap(), None);
    }

    #[test]
    fn unavailable_jellyfin_rows_never_play_but_persist_their_reference_again() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let reference = JellyfinRef {
            profile: "a".repeat(64),
            item: Uuid::new_v4(),
            edition: "cut".into(),
        };
        let local = config.join("local.flac");
        fs::write(&local, b"local").unwrap();
        let saved = ResumeQueue {
            entries: vec![
                Entry::Local(local.clone()),
                Entry::Jellyfin(JellyfinEntry {
                    jellyfin: reference.clone(),
                    waits: false,
                }),
            ],
            index: 0,
            position: 9.0,
            playback: Some(Playback {
                repeat: RepeatMode::Off,
                auto_advance: true,
                order: Vec::new(),
                lane: MediaLane::Video,
            }),
        };
        let rows = saved.unavailable_jellyfin_rows();
        assert_eq!(rows.len(), 1);
        assert!(jellyfin::is_direct_play(&rows[0]));
        assert!(jellyfin::is_unavailable_playlist_stream(&rows[0]));
        assert_eq!(jellyfin::direct_play_title(&rows[0]), None);

        let mut list = Playlist::default();
        assert!(saved.clone().restore_with_jellyfin(&mut list, rows.clone()));
        assert_eq!(list.items()[1], PlaylistItem::Url(rows[0].clone()));
        // The next quit writes the same reference, never the stand-in URI.
        let again = ResumeQueue::capture(&list, 9.0).expect("recaptured");
        assert_eq!(again.jellyfin_refs(), vec![reference.clone()]);
        save(config, &again).unwrap();
        assert!(
            !fs::read_to_string(config.join(STATE))
                .unwrap()
                .contains("okpjellyfin://")
        );
        assert_eq!(take(config).unwrap(), Some(again));

        // An unavailable current row is never a resume target.
        let mut current = saved.clone();
        current.index = 1;
        assert_eq!(current.current_source(&rows), None);
        list.set_current_index(1);
        assert_eq!(ResumeQueue::capture(&list, 9.0), None);
    }

    #[test]
    fn a_document_stays_until_its_queue_is_taken_and_only_that_one_goes() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let queue = fixture(config);
        let document = config.join(STATE);
        save(config, &queue).unwrap();

        // Read, and not shown: a player that ends now, in whatever way, costs nothing.
        let (_, stored) = claim(config).unwrap().unwrap();
        assert_eq!(stored.read().unwrap(), Some(queue.clone()));
        assert!(document.exists());

        // It goes to one launch.
        let (mine, _) = claim(config).unwrap().unwrap();
        let (other, _) = claim(config).unwrap().unwrap();
        assert!(mine.take_away().unwrap());
        assert!(!document.exists());
        assert!(!other.take_away().unwrap(), "two launches have it");

        // What was saved since, even the same queue, is not this one.
        save(config, &queue).unwrap();
        let (old, _) = claim(config).unwrap().unwrap();
        save(config, &queue).unwrap();
        assert!(!old.take_away().unwrap());
        assert!(old.without_file(Path::new("/x")).unwrap().is_none());
        assert_eq!(take(config).unwrap(), Some(queue));
    }

    #[test]
    fn a_document_that_cannot_be_removed_is_kept_or_shown_but_never_lost() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let queue = fixture(config);
        save(config, &queue).unwrap();
        let refused = || Err(ErrorKind::PermissionDenied.into());
        let taken = || -> Vec<PathBuf> {
            let entries = fs::read_dir(config).unwrap().flatten();
            let name = |path: &PathBuf| path.to_string_lossy().contains(TAKEN);
            entries.map(|entry| entry.path()).filter(name).collect()
        };

        // It stays at its place, and nothing beside it.
        let (document, _) = claim(config).unwrap().unwrap();
        assert!(
            document
                .take_away_by(|_, _| refused(), |_| Ok(()), 0)
                .is_err()
        );
        assert!(config.join(STATE).exists() && taken().is_empty());

        // It is off its place, and only cannot be deleted yet: its queue is shown once.
        let (send, tries) = std::sync::mpsc::channel();
        let mut left = 3;
        let taken_away = document.take_away_by(
            |from, to| fs::rename(from, to),
            move |path| {
                left -= 1;
                let _ = send.send(left);
                if left > 0 {
                    return refused();
                }
                fs::remove_file(path)
            },
            0,
        );
        assert!(taken_away.unwrap() && !config.join(STATE).exists());
        while tries.recv_timeout(Duration::from_secs(20)).unwrap() > 0 {}
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !taken().is_empty() {
            assert!(std::time::Instant::now() < deadline, "it was left behind");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Or the player had ended before that. A later launch sweeps it.
        let [old, new] = ["old", "new"].map(|name| config.join(format!("{TAKEN}{name}")));
        for path in [&old, &new] {
            fs::write(path, b"{}").unwrap();
        }
        let before = SystemTime::now() - 2 * SWEEP_AGE;
        let file = File::options().write(true).open(&old).unwrap();
        file.set_modified(before).unwrap();
        assert!(claim(config).unwrap().is_none());
        assert_eq!(taken(), [new]);
    }

    #[test]
    fn a_disk_that_fails_says_nothing_about_the_file_and_costs_no_document() {
        let dir = tempfile::tempdir().unwrap();
        let queue = fixture(dir.path());
        save(dir.path(), &queue).unwrap();
        let bytes = fs::read(dir.path().join(STATE)).unwrap();
        let answer = |error: io::Error| parse_with(&bytes, Slot::Shared, |_| Err(error));
        #[cfg(unix)]
        for code in [
            libc::EHOSTDOWN,
            libc::EIO,
            libc::ESTALE,
            libc::ETIMEDOUT,
            libc::EACCES,
        ] {
            assert!(
                answer(io::Error::from_raw_os_error(code)).is_err(),
                "{code}"
            );
        }
        #[cfg(windows)]
        for code in [5, 15, 21, 53, 64, 67, 121, 1231, 1232] {
            assert!(
                answer(io::Error::from_raw_os_error(code)).is_err(),
                "{code}"
            );
        }
        assert_eq!(answer(io::Error::from_raw_os_error(2)).unwrap(), None);
        assert_eq!(
            parse_with(&bytes, Slot::Shared, |_| Ok(None)).unwrap(),
            None
        );

        // The document is bad, whatever the disk says: nobody asks it.
        let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
        bad["position"] = json!(-1.0);
        let bad = bad.to_string();
        let read = parse_with(bad.as_bytes(), Slot::Shared, |_| panic!("asked"));
        assert_eq!(read.unwrap(), None);
    }

    #[test]
    fn a_disk_that_does_not_answer_at_the_quit_costs_no_queue() {
        type Ask = Box<dyn FnOnce(&Path) -> io::Result<Option<Fingerprint>> + Send>;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("profile");
        let queue = fixture(dir.path());
        let film = queue.current_path().unwrap().to_owned();
        let no_answer = if cfg!(windows) { 53 } else { 5 };
        let (silent, over) = mpsc::channel::<()>();
        let asks: [(&str, Ask); 2] = [
            (
                "an error",
                Box::new(move |_| Err(io::Error::from_raw_os_error(no_answer))),
            ),
            (
                "silence",
                Box::new(move |_| {
                    let _ = over.recv();
                    Ok(None)
                }),
            ),
        ];
        let wait = Some(Duration::from_millis(50));
        for (what, ask) in asks {
            let prepared = prepare_with(&config, Slot::Shared, &queue, wait, ask);
            prepared.unwrap().commit().unwrap();
            assert_eq!(read_document(&config)["current"], "no_answer", "{what}");
            assert_eq!(take(&config).unwrap().as_ref(), Some(&queue), "{what}");
        }
        drop(silent);

        // There was no answer, but there is one now: the film is gone, or it is something else.
        let written = || {
            let ask = move |_: &Path| Err(io::Error::from_raw_os_error(no_answer));
            prepare_with(&config, Slot::Shared, &queue, None, ask)
                .unwrap()
                .commit()
                .unwrap();
        };
        written();
        fs::remove_file(&film).unwrap();
        assert_eq!(take(&config).unwrap(), None);
        written();
        fs::create_dir(&film).unwrap();
        assert_eq!(take(&config).unwrap(), None);

        // A disk that says that the film is gone costs the queue at the quit.
        let wait = Some(Duration::from_secs(20));
        let gone = |_: &Path| Err(io::Error::from_raw_os_error(2));
        assert!(prepare_with(&config, Slot::Shared, &queue, wait, gone).is_err());
        assert!(prepare_with(&config, Slot::Shared, &queue, wait, |_| Ok(None)).is_err());
    }

    /// #1678: a drive that is not connected leaves nothing, or the empty folder it was mounted at.
    #[cfg(unix)]
    #[test]
    fn a_drive_that_is_away_costs_no_queue_and_one_without_the_film_does() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("profile");
        let [drive, away] = ["drive", "away"].map(|name| dir.path().join(name));
        fs::create_dir(&drive).unwrap();
        let film = drive.join("film.mkv");
        fs::write(&film, b"film").unwrap();
        fs::write(drive.join("other.mkv"), b"other").unwrap();
        let local = |path: PathBuf| ResumeQueue {
            entries: vec![Entry::Local(path)],
            index: 0,
            position: 77.0,
            playback: None,
        };
        let queue = local(film.clone());
        let unplug = || {
            fs::rename(&drive, &away).unwrap();
            fs::create_dir(&drive).unwrap();
        };
        let plug_in = || {
            fs::remove_dir(&drive).unwrap();
            fs::rename(&away, &drive).unwrap();
        };

        // It is away at the launch.
        save(&config, &queue).unwrap();
        unplug();
        let (document, stored) = claim(&config).unwrap().unwrap();
        assert!(stored.read().is_err());
        drop(document);
        plug_in();
        assert_eq!(take(&config).unwrap(), Some(queue.clone()));

        // It is pulled out while the film plays, with a limit and without one.
        for wait in [None, Some(Duration::from_secs(20))] {
            unplug();
            let prepared = prepare_with(&config, Slot::Shared, &queue, wait, Fingerprint::of);
            prepared.unwrap().commit().unwrap();
            plug_in();
            assert_eq!(take(&config).unwrap(), Some(queue.clone()));
        }
        for path in ["/Volumes/okp-not-there/a.mkv", "/run/media/okp/none/a.mkv"] {
            assert!(prepare(&config, &local(path.into())).is_ok());
        }

        // The drive is there, and the film is not on it.
        save(&config, &queue).unwrap();
        fs::remove_file(&film).unwrap();
        assert!(prepare(&config, &queue).is_err());
        assert_eq!(take(&config).unwrap(), None);
        assert_eq!(take(&config).unwrap(), None);
    }

    /// #1678: the numbers a drive and its files get when it is plugged in are no part of the film.
    #[cfg(unix)]
    #[test]
    fn a_drive_with_other_numbers_holds_the_same_film() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("profile");
        let queue = fixture(dir.path());
        // As for a film that was copied with its time.
        let film = File::options()
            .write(true)
            .open(queue.current_path().unwrap());
        let year = Duration::from_secs(365 * 24 * 3600);
        film.unwrap()
            .set_modified(SystemTime::now() - year)
            .unwrap();
        for (at, same) in [(0, true), (1, true), (2, false), (3, false)] {
            save(&config, &queue).unwrap();
            let path = config.join(STATE);
            let mut document: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let number = &mut document["current"]["identity"][at];
            *number = (number.as_i64().unwrap() + 1).into();
            fs::write(&path, document.to_string()).unwrap();
            assert_eq!(take(&config).unwrap().is_some(), same, "{at}");
        }
    }

    /// exFAT on Linux: the time of the last change is the modification time after the drive is
    /// plugged in again.
    #[cfg(unix)]
    #[test]
    fn a_drive_that_keeps_no_time_of_the_change_holds_the_same_film() {
        let copied = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 120_000_000);
        let film = |size, modified, changed: (i64, i64)| Fingerprint {
            size,
            modified,
            identity: (1, 2, changed.0, changed.1),
        };
        let then = film(7, copied, (1_750_000_000, 5));
        let same = |now: Fingerprint| now.is_still(&then);
        assert!(same(film(7, copied, (1_700_000_000, 120_000_000))));
        assert!(!same(film(7, copied, (1_700_000_000, 120_000_001))));
        assert!(!same(film(7, copied, (1_700_000_001, 120_000_000))));
        assert!(!same(film(8, copied, (1_700_000_000, 120_000_000))));
        let later = copied + Duration::from_secs(1);
        assert!(!same(film(7, later, (1_700_000_001, 120_000_000))));
    }

    #[test]
    fn windows_says_that_a_file_is_gone_with_two_numbers_only() {
        for root in [true, false] {
            assert!(windows_says_gone(Some(2), || root));
            assert_eq!(windows_says_gone(Some(3), || root), root);
            for code in [5, 15, 21, 53, 64, 67, 121, 1231, 1232] {
                assert!(!windows_says_gone(Some(code), || root), "{code}");
            }
            assert!(!windows_says_gone(None, || root));
        }
    }

    #[test]
    fn a_file_in_the_trash_leaves_a_document_that_nobody_has_shown() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("profile");
        let mut queue = fixture(dir.path());
        let gone = dir.path().join("gone.flac");
        queue.entries.insert(0, Entry::Local(gone.clone()));
        queue
            .entries
            .push(Entry::Local(dir.path().join("other.flac")));
        queue.index = 1;
        save(&config, &queue).unwrap();
        let (document, _) = claim(&config).unwrap().unwrap();
        // The disk of the current file is not asked: here it is not even there.
        let current = queue.entries[1].clone();
        let film = current.local_path().unwrap();
        let away = dir.path().join("away");
        fs::rename(film, &away).unwrap();
        let document = document.without_file(Path::new("/none")).unwrap().unwrap();
        let document = document.without_file(&gone).unwrap().unwrap();
        fs::rename(&away, film).unwrap();
        // The rename changed the time of its entry, so what is known of it is compared here.
        let bytes = fs::read(config.join(STATE)).unwrap();
        let (left, _) = decode(&bytes).unwrap();
        assert_eq!(left.entries, queue.entries[1..]);
        assert_eq!((left.index, left.position), (0, queue.position));

        // The file it stops in takes it along.
        assert!(document.without_file(film).unwrap().is_none());
        assert!(!config.join(STATE).exists());
    }

    #[test]
    fn keep_puts_a_claimed_queue_back_without_replacing_a_newer_save() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let older = fixture(config);
        keep(config, &older).unwrap();
        assert_eq!(take(config).unwrap(), Some(older.clone()));

        let mut newer = older.clone();
        newer.position = 99.0;
        save(config, &newer).unwrap();
        assert!(keep(config, &older).is_err());
        assert_eq!(take(config).unwrap(), Some(newer));
    }

    #[test]
    fn contains_source_matches_smb_rows_regardless_of_inline_userinfo() {
        let with_creds = PlaylistItem::Url("smb://alice:secret@nas.example/media/song.flac".into());
        let clean = PlaylistItem::Url("smb://nas.example/media/song.flac".into());
        let list = Playlist::from_items(vec![with_creds], None, false);
        assert!(contains_source(&list, &clean));
    }
}
