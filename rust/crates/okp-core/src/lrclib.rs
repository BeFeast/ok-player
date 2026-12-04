//! On-demand Level 1 LRCLIB lyrics lookup, metadata/fuzzy matching, bounded disk
//! cache, cancellation, and privacy/opt-in rules.
//!
//! All portable lyrics resolution rules live here so desktop shells only present
//! the projected state and forward explicit user intents. Local sidecar `.lrc`
//! discovery from [`crate::lyrics`] always takes precedence over cached and
//! online lyrics, a local disk cache hit avoids any network request, and Private
//! Mode suppresses both outbound LRCLIB traffic and cache writes.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::lrc::{self, LrcDocument};
use crate::lyrics::{
    LYRICS_EMPTY_MESSAGE, LYRICS_HEADER, LYRICS_INVALID_MESSAGE, LYRICS_PLAIN_HEADER, LocalLyrics,
    LocalLyricsStatus, load_sidecar,
};

/// Default public LRCLIB endpoint (self-hostable; overridable in settings or tests).
pub const DEFAULT_LRCLIB_BASE_URL: &str = "https://lrclib.net";

/// Default HTTP timeout for LRCLIB lookups (12 seconds, matching the Windows service).
pub const DEFAULT_LRCLIB_TIMEOUT_MS: u64 = 12_000;

/// Upper bound on configurable LRCLIB timeout (60 seconds).
pub const MAX_LRCLIB_TIMEOUT_MS: u64 = 60_000;

/// Upper bound on an LRCLIB HTTP response or cached JSON entry (1 MiB).
pub const MAX_LRCLIB_RESPONSE_BYTES: u64 = 1024 * 1024;

/// Descriptive User-Agent requested by LRCLIB's API guidelines.
pub const LRCLIB_USER_AGENT: &str = concat!(
    "OK Player/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/BeFeast/ok-player)"
);

/// Current schema version for cached lyrics JSON entries on disk.
pub const CACHE_ENTRY_VERSION: u32 = 1;

/// Honest status copy for local and online lyrics states.
pub const LYRICS_LOADING_LOCAL_MESSAGE: &str = "Loading local lyrics…";
pub const LYRICS_LOADING_ONLINE_MESSAGE: &str = "Searching LRCLIB for lyrics…";
pub const LYRICS_LOADING_ONLINE_DETAIL: &str = "Matching track metadata against LRCLIB.";
pub const LYRICS_MISSING_DETAIL_LOCAL_AND_ONLINE: &str =
    "Look up online with LRCLIB or place a matching .lrc file next to the audio file.";
pub const LYRICS_MISSING_DETAIL_LOCAL_ONLY: &str =
    "Place a matching .lrc file next to the audio file.";
pub const LYRICS_INVALID_DETAIL: &str =
    "Check that the sidecar .lrc file contains valid UTF-8 lyrics.";
pub const LYRICS_INSTRUMENTAL_MESSAGE: &str = "Instrumental track";
pub const LYRICS_INSTRUMENTAL_DETAIL: &str = "LRCLIB marks this track as instrumental.";
pub const LYRICS_NOT_FOUND_MESSAGE: &str = "No lyrics found on LRCLIB";
pub const LYRICS_NOT_FOUND_DETAIL: &str =
    "No matching lyrics were returned for this track's metadata.";
pub const LYRICS_TIMEOUT_MESSAGE: &str = "Lyrics lookup timed out";
pub const LYRICS_TIMEOUT_DETAIL: &str = "LRCLIB did not respond in time. Try again.";
pub const LYRICS_ERROR_MESSAGE: &str = "Online lyrics lookup failed";
pub const LYRICS_ERROR_DETAIL: &str = "Could not reach LRCLIB. Try again later.";
pub const LYRICS_PRIVATE_SESSION_MESSAGE: &str =
    "Online lyrics lookup is disabled in a private session";
pub const LYRICS_PRIVATE_SESSION_DETAIL: &str =
    "Turn off Private Session to search LRCLIB, or use a local .lrc sidecar.";
pub const LYRICS_MISSING_METADATA_MESSAGE: &str =
    "Track metadata is needed for online lyrics lookup";
pub const LYRICS_MISSING_METADATA_DETAIL: &str =
    "Add artist or title tags, or place a matching .lrc file next to the audio file.";
pub const LYRICS_CANCELLED_MESSAGE: &str = "Lyrics lookup cancelled";
pub const LYRICS_CANCELLED_DETAIL: &str = "You can search LRCLIB again anytime.";

/// Track metadata extracted from audio tags and duration for cache keying and LRCLIB queries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricsMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_seconds: Option<f64>,
}

impl LyricsMetadata {
    #[must_use]
    pub fn trimmed_title(&self) -> Option<&str> {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn trimmed_artist(&self) -> Option<&str> {
        self.artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn trimmed_album(&self) -> Option<&str> {
        self.album
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Rounded whole-second duration when finite and positive.
    #[must_use]
    pub fn rounded_duration(&self) -> Option<u64> {
        self.duration_seconds
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .map(|seconds| seconds.round() as u64)
            .filter(|seconds| *seconds > 0)
    }

    /// Whether there is enough tag metadata to attempt an LRCLIB lookup (at least a title).
    #[must_use]
    pub fn has_lookup_metadata(&self) -> bool {
        self.trimmed_title().is_some()
    }

    /// Whether `/api/get` exact lookup has all required parameters (artist, track, duration).
    #[must_use]
    pub fn can_exact_lookup(&self) -> bool {
        self.trimmed_artist().is_some()
            && self.trimmed_title().is_some()
            && self.rounded_duration().is_some()
    }

    /// Stable SHA-256 hex cache key derived from normalized metadata, or `None` when
    /// the track has no usable title tag.
    #[must_use]
    pub fn cache_key(&self) -> Option<String> {
        let title = self.trimmed_title()?;
        let artist = self.trimmed_artist().unwrap_or("");
        let album = self.trimmed_album().unwrap_or("");
        let duration = self
            .rounded_duration()
            .map(|secs| secs.to_string())
            .unwrap_or_default();
        let canonical = format!(
            "{}|{}|{}|{}",
            artist.to_lowercase(),
            title.to_lowercase(),
            album.to_lowercase(),
            duration
        );
        let digest = Sha256::digest(canonical.as_bytes());
        let mut hex = String::with_capacity(32);
        for byte in &digest[..16] {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Some(hex)
    }
}

/// Privacy and opt-in rules for Level 1 lyrics resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LyricsLookupPolicy {
    pub private_session: bool,
    pub online_requested: bool,
}

/// Decision produced by evaluating [`LyricsLookupPolicy`] against track metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineLookupPermission {
    /// Explicit online lookup is allowed and metadata is usable.
    Allowed,
    /// Only local resolution (sidecar + cache) was requested; do not contact the network.
    NotRequested,
    /// Private Session is active; never contact LRCLIB or write cache.
    BlockedByPrivacy,
    /// Track lacks required tag metadata (title) for an LRCLIB query.
    MissingMetadata,
}

impl LyricsLookupPolicy {
    #[must_use]
    pub fn evaluate(self, metadata: &LyricsMetadata) -> OnlineLookupPermission {
        if !self.online_requested {
            return OnlineLookupPermission::NotRequested;
        }
        if self.private_session {
            return OnlineLookupPermission::BlockedByPrivacy;
        }
        if !metadata.has_lookup_metadata() {
            return OnlineLookupPermission::MissingMetadata;
        }
        OnlineLookupPermission::Allowed
    }

    /// Cache writes are forbidden in Private Session so no trace is left on disk.
    #[must_use]
    pub fn allow_cache_write(self) -> bool {
        !self.private_session
    }
}

/// Configuration for the LRCLIB HTTP endpoint and request timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LrcLibConfig {
    pub base_url: String,
    pub timeout: Duration,
}

impl Default for LrcLibConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_LRCLIB_BASE_URL.to_owned(),
            timeout: Duration::from_millis(DEFAULT_LRCLIB_TIMEOUT_MS),
        }
    }
}

/// Validate and normalize an LRCLIB base URL (accepts `http://` or `https://` with a host).
pub fn normalize_base_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("LRCLIB base URL must not be empty");
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("LRCLIB base URL must not contain whitespace or control characters");
    }
    let rest = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else {
        return Err("LRCLIB base URL must start with http:// or https://");
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return Err("LRCLIB base URL must include a host");
    }
    if rest.contains('?') || rest.contains('#') {
        return Err("LRCLIB base URL must not contain a query string or fragment");
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

/// Validate a configurable timeout in milliseconds.
pub fn validate_timeout_ms(timeout_ms: u64) -> Result<Duration, &'static str> {
    if timeout_ms == 0 || timeout_ms > MAX_LRCLIB_TIMEOUT_MS {
        return Err("LRCLIB timeout must be between 1 and 60000 ms");
    }
    Ok(Duration::from_millis(timeout_ms))
}

/// RFC 3986 query component percent-encoding.
#[must_use]
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Build the LRCLIB `/api/get` exact lookup URL when exact metadata is available.
#[must_use]
pub fn build_exact_url(base_url: &str, metadata: &LyricsMetadata) -> Option<String> {
    let artist = metadata.trimmed_artist()?;
    let track = metadata.trimmed_title()?;
    let duration = metadata.rounded_duration()?;
    let album = metadata.trimmed_album().unwrap_or("");
    let base = base_url.trim_end_matches('/');
    Some(format!(
        "{base}/api/get?artist_name={}&track_name={}&album_name={}&duration={duration}",
        percent_encode(artist),
        percent_encode(track),
        percent_encode(album),
    ))
}

/// Build the LRCLIB `/api/search` fuzzy lookup URL.
#[must_use]
pub fn build_search_url(base_url: &str, metadata: &LyricsMetadata) -> Option<String> {
    let track = metadata.trimmed_title()?;
    let base = base_url.trim_end_matches('/');
    if let Some(artist) = metadata.trimmed_artist() {
        Some(format!(
            "{base}/api/search?artist_name={}&track_name={}",
            percent_encode(artist),
            percent_encode(track),
        ))
    } else {
        Some(format!("{base}/api/search?q={}", percent_encode(track)))
    }
}

/// One LRCLIB track record returned by `/api/get` or `/api/search`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LrcLibRecord {
    #[serde(rename = "trackName", default)]
    pub track_name: Option<String>,
    #[serde(rename = "artistName", default)]
    pub artist_name: Option<String>,
    #[serde(rename = "albumName", default)]
    pub album_name: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(rename = "syncedLyrics", default)]
    pub synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics", default)]
    pub plain_lyrics: Option<String>,
}

/// Where a resolved lyrics sheet came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsOrigin {
    None,
    Sidecar,
    Cache,
    LrclibExact,
    LrclibSearch,
    /// Synced lyrics delivered with a karaoke (stem separation) job.
    Karaoke,
}

/// Outcome of resolving local and/or online lyrics for one track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedLyricsStatus {
    Synced,
    Plain,
    Instrumental,
    Missing,
    Invalid,
    NotFound,
    Timeout,
    Error,
    Cancelled,
}

/// Portable resolved lyrics result across local sidecar, cache, and LRCLIB.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLyrics {
    pub status: ResolvedLyricsStatus,
    pub origin: LyricsOrigin,
    pub document: LrcDocument,
    pub message: Option<&'static str>,
    pub detail: Option<&'static str>,
}

impl ResolvedLyrics {
    #[must_use]
    pub fn from_local(local: LocalLyrics) -> Self {
        match local.status {
            LocalLyricsStatus::Synced => Self {
                status: ResolvedLyricsStatus::Synced,
                origin: LyricsOrigin::Sidecar,
                document: local.document,
                message: None,
                detail: None,
            },
            LocalLyricsStatus::Plain => Self {
                status: ResolvedLyricsStatus::Plain,
                origin: LyricsOrigin::Sidecar,
                document: local.document,
                message: None,
                detail: None,
            },
            LocalLyricsStatus::Missing => Self::missing(),
            LocalLyricsStatus::Invalid => Self {
                status: ResolvedLyricsStatus::Invalid,
                origin: LyricsOrigin::Sidecar,
                document: LrcDocument::default(),
                message: Some(LYRICS_INVALID_MESSAGE),
                detail: Some(LYRICS_INVALID_DETAIL),
            },
        }
    }

    #[must_use]
    pub fn missing() -> Self {
        Self {
            status: ResolvedLyricsStatus::Missing,
            origin: LyricsOrigin::None,
            document: LrcDocument::default(),
            message: Some(LYRICS_EMPTY_MESSAGE),
            detail: None,
        }
    }

    #[must_use]
    pub fn instrumental(origin: LyricsOrigin) -> Self {
        Self {
            status: ResolvedLyricsStatus::Instrumental,
            origin,
            document: LrcDocument::default(),
            message: Some(LYRICS_INSTRUMENTAL_MESSAGE),
            detail: Some(LYRICS_INSTRUMENTAL_DETAIL),
        }
    }

    #[must_use]
    pub fn not_found() -> Self {
        Self {
            status: ResolvedLyricsStatus::NotFound,
            origin: LyricsOrigin::None,
            document: LrcDocument::default(),
            message: Some(LYRICS_NOT_FOUND_MESSAGE),
            detail: Some(LYRICS_NOT_FOUND_DETAIL),
        }
    }

    #[must_use]
    pub fn timeout() -> Self {
        Self {
            status: ResolvedLyricsStatus::Timeout,
            origin: LyricsOrigin::None,
            document: LrcDocument::default(),
            message: Some(LYRICS_TIMEOUT_MESSAGE),
            detail: Some(LYRICS_TIMEOUT_DETAIL),
        }
    }

    #[must_use]
    pub fn error() -> Self {
        Self {
            status: ResolvedLyricsStatus::Error,
            origin: LyricsOrigin::None,
            document: LrcDocument::default(),
            message: Some(LYRICS_ERROR_MESSAGE),
            detail: Some(LYRICS_ERROR_DETAIL),
        }
    }

    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            status: ResolvedLyricsStatus::Cancelled,
            origin: LyricsOrigin::None,
            document: LrcDocument::default(),
            message: Some(LYRICS_CANCELLED_MESSAGE),
            detail: Some(LYRICS_CANCELLED_DETAIL),
        }
    }

    #[must_use]
    pub fn header(&self) -> &'static str {
        match self.status {
            ResolvedLyricsStatus::Plain => LYRICS_PLAIN_HEADER,
            _ => LYRICS_HEADER,
        }
    }

    /// Active line index for synced lyrics at `position_seconds`.
    #[must_use]
    pub fn active_index(&self, position_seconds: f64) -> Option<usize> {
        if self.status != ResolvedLyricsStatus::Synced || !position_seconds.is_finite() {
            return None;
        }
        lrc::active_index(&self.document.lines, position_seconds)
    }

    /// Project down to the backward-compatible [`LocalLyrics`] shape.
    #[must_use]
    pub fn to_local_compat(&self) -> LocalLyrics {
        match self.status {
            ResolvedLyricsStatus::Synced => LocalLyrics {
                status: LocalLyricsStatus::Synced,
                document: self.document.clone(),
            },
            ResolvedLyricsStatus::Plain => LocalLyrics {
                status: LocalLyricsStatus::Plain,
                document: self.document.clone(),
            },
            ResolvedLyricsStatus::Invalid => LocalLyrics::invalid(),
            _ => LocalLyrics::missing(),
        }
    }
}

/// On-disk cached lyrics entry kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CachedLyricsKind {
    Synced,
    Plain,
    Instrumental,
}

/// Atomic JSON cache entry persisted under `<cache_dir>/lyrics/<key>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLyricsEntry {
    pub version: u32,
    pub kind: CachedLyricsKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Bounded atomic disk cache for LRCLIB lookups.
#[derive(Debug, Clone)]
pub struct LyricsCache {
    dir: PathBuf,
}

impl LyricsCache {
    #[must_use]
    pub fn new(cache_root: &Path) -> Self {
        Self {
            dir: cache_root.join("lyrics"),
        }
    }

    #[must_use]
    pub fn entry_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.json"))
    }

    /// Read a cached lyrics entry if present, bounded, and valid. Corrupt or
    /// oversized files are treated as a cache miss so playback never stalls.
    #[must_use]
    pub fn read(&self, metadata: &LyricsMetadata) -> Option<ResolvedLyrics> {
        let key = metadata.cache_key()?;
        let path = self.entry_path(&key);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(_) => return None,
        };
        if let Ok(meta) = file.metadata()
            && (!meta.is_file() || meta.len() > MAX_LRCLIB_RESPONSE_BYTES)
        {
            return None;
        }
        let mut bytes = Vec::new();
        if file
            .take(MAX_LRCLIB_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_LRCLIB_RESPONSE_BYTES
        {
            return None;
        }
        let entry: CachedLyricsEntry = serde_json::from_slice(&bytes).ok()?;
        if entry.version != CACHE_ENTRY_VERSION {
            return None;
        }
        match entry.kind {
            CachedLyricsKind::Instrumental => {
                Some(ResolvedLyrics::instrumental(LyricsOrigin::Cache))
            }
            CachedLyricsKind::Synced | CachedLyricsKind::Plain => {
                let text = entry.text.as_deref()?;
                let document = lrc::parse(Some(text));
                if document.is_empty() {
                    return None;
                }
                let status = if document.has_timings {
                    ResolvedLyricsStatus::Synced
                } else {
                    ResolvedLyricsStatus::Plain
                };
                Some(ResolvedLyrics {
                    status,
                    origin: LyricsOrigin::Cache,
                    document,
                    message: None,
                    detail: None,
                })
            }
        }
    }

    /// Atomically persist a resolved entry to `<cache_dir>/lyrics/<key>.json`.
    /// Best-effort: returns `false` on I/O error without failing playback.
    pub fn write(&self, metadata: &LyricsMetadata, entry: &CachedLyricsEntry) -> bool {
        let Some(key) = metadata.cache_key() else {
            return false;
        };
        if fs::create_dir_all(&self.dir).is_err() {
            return false;
        }
        let Ok(mut temp) = tempfile::NamedTempFile::new_in(&self.dir) else {
            return false;
        };
        let Ok(bytes) = serde_json::to_vec(entry) else {
            return false;
        };
        if temp.write_all(&bytes).is_err() || temp.flush().is_err() {
            return false;
        }
        temp.persist(self.entry_path(&key)).is_ok()
    }
}

/// Raw HTTP response returned by [`LrcLibTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Transport-level failure while contacting an LRCLIB endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpFetchError {
    Cancelled,
    Timeout,
    ResponseTooLarge,
    Network(String),
}

/// Injectable HTTP GET transport so LRCLIB lookups never hit the public internet in tests.
pub trait LrcLibTransport: Send + Sync {
    fn get(
        &self,
        url: &str,
        user_agent: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, HttpFetchError>;
}

/// Production HTTP transport backed by `ureq`.
#[derive(Debug, Default)]
pub struct UreqLrcLibTransport;

impl LrcLibTransport for UreqLrcLibTransport {
    fn get(
        &self,
        url: &str,
        user_agent: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, HttpFetchError> {
        if cancel.load(Ordering::Acquire) {
            return Err(HttpFetchError::Cancelled);
        }
        let mut config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout.min(Duration::from_secs(5))))
            .timeout_recv_response(Some(timeout))
            .max_redirects(3)
            .http_status_as_error(false);
        if is_loopback_url(url) {
            config = config.proxy(None);
        }
        let agent = ureq::Agent::new_with_config(config.build());
        let response = agent
            .get(url)
            .header("User-Agent", user_agent)
            .header("Accept", "application/json")
            .call()
            .map_err(|error| {
                if cancel.load(Ordering::Acquire) {
                    HttpFetchError::Cancelled
                } else if matches!(error, ureq::Error::Timeout(_)) {
                    HttpFetchError::Timeout
                } else {
                    HttpFetchError::Network(error.to_string())
                }
            })?;

        if cancel.load(Ordering::Acquire) {
            return Err(HttpFetchError::Cancelled);
        }

        let status = response.status().as_u16();
        let mut reader = response
            .into_body()
            .into_reader()
            .take(MAX_LRCLIB_RESPONSE_BYTES + 1);
        let mut body = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(HttpFetchError::Cancelled);
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    body.extend_from_slice(&chunk[..read]);
                    if body.len() as u64 > MAX_LRCLIB_RESPONSE_BYTES {
                        return Err(HttpFetchError::ResponseTooLarge);
                    }
                }
                Err(error)
                    if error.kind() == ErrorKind::TimedOut
                        || error.kind() == ErrorKind::WouldBlock =>
                {
                    return Err(HttpFetchError::Timeout);
                }
                Err(error) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(HttpFetchError::Cancelled);
                    }
                    return Err(HttpFetchError::Network(error.to_string()));
                }
            }
        }
        Ok(HttpResponse { status, body })
    }
}

fn is_loopback_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://127.0.0.1/")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://localhost/")
        || url.starts_with("http://[::1]:")
        || url.starts_with("http://[::1]/")
}

/// Resolve only local lyrics sources (sidecar `.lrc` first, then disk cache).
/// Guaranteed to perform zero network I/O.
#[must_use]
pub fn resolve_local(
    media_path: Option<&Path>,
    metadata: &LyricsMetadata,
    cache_root: Option<&Path>,
) -> ResolvedLyrics {
    if let Some(path) = media_path {
        let local = load_sidecar(path);
        match local.status {
            LocalLyricsStatus::Synced | LocalLyricsStatus::Plain | LocalLyricsStatus::Invalid => {
                return ResolvedLyrics::from_local(local);
            }
            LocalLyricsStatus::Missing => {}
        }
    }
    if let Some(root) = cache_root
        && let Some(cached) = LyricsCache::new(root).read(metadata)
    {
        return cached;
    }
    ResolvedLyrics::missing()
}

/// Resolve lyrics on demand: sidecar → cache → LRCLIB `/api/get` → LRCLIB `/api/search`.
///
/// Honours `policy` (never contacts the network or writes cache in Private Session)
/// and `cancel` (stops promptly and never writes cache once cancelled).
pub fn resolve_online(
    media_path: Option<&Path>,
    metadata: &LyricsMetadata,
    cache_root: Option<&Path>,
    config: &LrcLibConfig,
    policy: LyricsLookupPolicy,
    cancel: &AtomicBool,
    transport: &dyn LrcLibTransport,
) -> ResolvedLyrics {
    if cancel.load(Ordering::Acquire) {
        return ResolvedLyrics::cancelled();
    }

    // 1) Local sidecar and 2) disk cache always win without network traffic.
    let local = resolve_local(media_path, metadata, cache_root);
    if local.status != ResolvedLyricsStatus::Missing {
        return local;
    }

    // 3) Enforce privacy and opt-in rules before touching the network.
    match policy.evaluate(metadata) {
        OnlineLookupPermission::NotRequested => return ResolvedLyrics::missing(),
        OnlineLookupPermission::BlockedByPrivacy => {
            return ResolvedLyrics {
                status: ResolvedLyricsStatus::Missing,
                origin: LyricsOrigin::None,
                document: LrcDocument::default(),
                message: Some(LYRICS_PRIVATE_SESSION_MESSAGE),
                detail: Some(LYRICS_PRIVATE_SESSION_DETAIL),
            };
        }
        OnlineLookupPermission::MissingMetadata => {
            return ResolvedLyrics {
                status: ResolvedLyricsStatus::Missing,
                origin: LyricsOrigin::None,
                document: LrcDocument::default(),
                message: Some(LYRICS_MISSING_METADATA_MESSAGE),
                detail: Some(LYRICS_MISSING_METADATA_DETAIL),
            };
        }
        OnlineLookupPermission::Allowed => {}
    }

    let base_url = match normalize_base_url(&config.base_url) {
        Ok(url) => url,
        Err(_) => return ResolvedLyrics::error(),
    };

    // 4) Exact match via `/api/get` when artist, track, and duration are available.
    if let Some(exact_url) = build_exact_url(&base_url, metadata) {
        match fetch_exact(&exact_url, config.timeout, cancel, transport) {
            FetchStep::Hit(resolved, cache_entry) => {
                persist_if_allowed(cache_root, metadata, &cache_entry, policy, cancel);
                return resolved;
            }
            FetchStep::Miss => {}
            FetchStep::Cancelled => return ResolvedLyrics::cancelled(),
            FetchStep::Timeout => return ResolvedLyrics::timeout(),
            FetchStep::Error => return ResolvedLyrics::error(),
        }
    }

    if cancel.load(Ordering::Acquire) {
        return ResolvedLyrics::cancelled();
    }

    // 5) Fuzzy fallback via `/api/search`.
    let Some(search_url) = build_search_url(&base_url, metadata) else {
        return ResolvedLyrics::not_found();
    };
    match fetch_search(&search_url, metadata, config.timeout, cancel, transport) {
        FetchStep::Hit(resolved, cache_entry) => {
            persist_if_allowed(cache_root, metadata, &cache_entry, policy, cancel);
            resolved
        }
        FetchStep::Miss => ResolvedLyrics::not_found(),
        FetchStep::Cancelled => ResolvedLyrics::cancelled(),
        FetchStep::Timeout => ResolvedLyrics::timeout(),
        FetchStep::Error => ResolvedLyrics::error(),
    }
}

enum FetchStep {
    Hit(ResolvedLyrics, CachedLyricsEntry),
    Miss,
    Cancelled,
    Timeout,
    Error,
}

fn persist_if_allowed(
    cache_root: Option<&Path>,
    metadata: &LyricsMetadata,
    entry: &CachedLyricsEntry,
    policy: LyricsLookupPolicy,
    cancel: &AtomicBool,
) {
    if !policy.allow_cache_write() || cancel.load(Ordering::Acquire) {
        return;
    }
    if let Some(root) = cache_root {
        let _ = LyricsCache::new(root).write(metadata, entry);
    }
}

fn fetch_exact(
    url: &str,
    timeout: Duration,
    cancel: &AtomicBool,
    transport: &dyn LrcLibTransport,
) -> FetchStep {
    let response = match transport.get(url, LRCLIB_USER_AGENT, timeout, cancel) {
        Ok(response) => response,
        Err(HttpFetchError::Cancelled) => return FetchStep::Cancelled,
        Err(HttpFetchError::Timeout) => return FetchStep::Timeout,
        Err(HttpFetchError::ResponseTooLarge | HttpFetchError::Network(_)) => {
            return FetchStep::Error;
        }
    };
    if response.status == 404 {
        return FetchStep::Miss;
    }
    if !(200..300).contains(&response.status) {
        return FetchStep::Error;
    }
    let Ok(record) = serde_json::from_slice::<LrcLibRecord>(&response.body) else {
        return FetchStep::Error;
    };
    interpret_record(&record, LyricsOrigin::LrclibExact)
        .map_or(FetchStep::Miss, |(resolved, entry)| {
            FetchStep::Hit(resolved, entry)
        })
}

fn fetch_search(
    url: &str,
    metadata: &LyricsMetadata,
    timeout: Duration,
    cancel: &AtomicBool,
    transport: &dyn LrcLibTransport,
) -> FetchStep {
    let response = match transport.get(url, LRCLIB_USER_AGENT, timeout, cancel) {
        Ok(response) => response,
        Err(HttpFetchError::Cancelled) => return FetchStep::Cancelled,
        Err(HttpFetchError::Timeout) => return FetchStep::Timeout,
        Err(HttpFetchError::ResponseTooLarge | HttpFetchError::Network(_)) => {
            return FetchStep::Error;
        }
    };
    if response.status == 404 {
        return FetchStep::Miss;
    }
    if !(200..300).contains(&response.status) {
        return FetchStep::Error;
    }
    let Ok(records) = serde_json::from_slice::<Vec<LrcLibRecord>>(&response.body) else {
        return FetchStep::Error;
    };
    select_best_search_match(&records, metadata)
        .and_then(|record| interpret_record(record, LyricsOrigin::LrclibSearch))
        .map_or(FetchStep::Miss, |(resolved, entry)| {
            FetchStep::Hit(resolved, entry)
        })
}

fn interpret_record(
    record: &LrcLibRecord,
    origin: LyricsOrigin,
) -> Option<(ResolvedLyrics, CachedLyricsEntry)> {
    if record.instrumental {
        return Some((
            ResolvedLyrics::instrumental(origin),
            CachedLyricsEntry {
                version: CACHE_ENTRY_VERSION,
                kind: CachedLyricsKind::Instrumental,
                text: None,
            },
        ));
    }

    if let Some(synced) = record
        .synced_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let document = lrc::parse(Some(synced));
        if !document.is_empty() {
            let (status, kind) = if document.has_timings {
                (ResolvedLyricsStatus::Synced, CachedLyricsKind::Synced)
            } else {
                (ResolvedLyricsStatus::Plain, CachedLyricsKind::Plain)
            };
            return Some((
                ResolvedLyrics {
                    status,
                    origin,
                    document,
                    message: None,
                    detail: None,
                },
                CachedLyricsEntry {
                    version: CACHE_ENTRY_VERSION,
                    kind,
                    text: Some(synced.to_owned()),
                },
            ));
        }
    }

    if let Some(plain) = record
        .plain_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let document = lrc::parse(Some(plain));
        if !document.is_empty() {
            let (status, kind) = if document.has_timings {
                (ResolvedLyricsStatus::Synced, CachedLyricsKind::Synced)
            } else {
                (ResolvedLyricsStatus::Plain, CachedLyricsKind::Plain)
            };
            return Some((
                ResolvedLyrics {
                    status,
                    origin,
                    document,
                    message: None,
                    detail: None,
                },
                CachedLyricsEntry {
                    version: CACHE_ENTRY_VERSION,
                    kind,
                    text: Some(plain.to_owned()),
                },
            ));
        }
    }

    None
}

/// Rank `/api/search` fuzzy hits: prefer synced over plain, prefer exact title/artist
/// matches, and break ties by closest duration. Only return an instrumental entry if
/// no vocal lyrics match exists.
#[must_use]
pub fn select_best_search_match<'a>(
    hits: &'a [LrcLibRecord],
    metadata: &LyricsMetadata,
) -> Option<&'a LrcLibRecord> {
    let target_title = metadata.trimmed_title().map(str::to_lowercase);
    let target_artist = metadata.trimmed_artist().map(str::to_lowercase);
    let target_duration = metadata
        .duration_seconds
        .filter(|d| d.is_finite() && *d > 0.0);

    let mut best_vocal: Option<(&LrcLibRecord, (u8, u8, i64))> = None;
    let mut best_instrumental: Option<(&LrcLibRecord, (u8, i64))> = None;

    for hit in hits {
        let name_score = text_match_score(
            hit.track_name.as_deref(),
            target_title.as_deref(),
            hit.artist_name.as_deref(),
            target_artist.as_deref(),
        );
        let duration_penalty = duration_penalty_ms(hit.duration, target_duration);

        if hit.instrumental {
            let key = (name_score, -duration_penalty);
            if best_instrumental
                .as_ref()
                .is_none_or(|(_, best_key)| key > *best_key)
            {
                best_instrumental = Some((hit, key));
            }
            continue;
        }

        let has_synced = hit
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_plain = hit
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_synced && !has_plain {
            continue;
        }

        let sync_rank = u8::from(has_synced);
        let key = (sync_rank, name_score, -duration_penalty);
        if best_vocal
            .as_ref()
            .is_none_or(|(_, best_key)| key > *best_key)
        {
            best_vocal = Some((hit, key));
        }
    }

    best_vocal
        .map(|(record, _)| record)
        .or_else(|| best_instrumental.map(|(record, _)| record))
}

fn text_match_score(
    hit_title: Option<&str>,
    target_title: Option<&str>,
    hit_artist: Option<&str>,
    target_artist: Option<&str>,
) -> u8 {
    let mut score = 0u8;
    if let (Some(hit), Some(target)) = (hit_title.map(|s| s.trim().to_lowercase()), target_title) {
        if hit == target {
            score += 2;
        } else if hit.contains(target) || target.contains(&hit) {
            score += 1;
        }
    }
    if let (Some(hit), Some(target)) = (hit_artist.map(|s| s.trim().to_lowercase()), target_artist)
    {
        if hit == target {
            score += 2;
        } else if hit.contains(target) || target.contains(&hit) {
            score += 1;
        }
    }
    score
}

fn duration_penalty_ms(hit_duration: Option<f64>, target_duration: Option<f64>) -> i64 {
    match (
        hit_duration.filter(|d| d.is_finite() && *d > 0.0),
        target_duration,
    ) {
        (Some(hit), Some(target)) => ((hit - target).abs() * 1000.0).round() as i64,
        _ => i64::MAX / 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_test_fixtures::unique_temp_dir;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    struct StubTransport {
        responses: Mutex<Vec<Result<HttpResponse, HttpFetchError>>>,
        requests: Mutex<Vec<String>>,
    }

    impl StubTransport {
        fn new(responses: Vec<Result<HttpResponse, HttpFetchError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl LrcLibTransport for StubTransport {
        fn get(
            &self,
            url: &str,
            _user_agent: &str,
            _timeout: Duration,
            cancel: &AtomicBool,
        ) -> Result<HttpResponse, HttpFetchError> {
            if cancel.load(Ordering::Acquire) {
                return Err(HttpFetchError::Cancelled);
            }
            self.requests.lock().unwrap().push(url.to_owned());
            let mut responses = self.responses.lock().unwrap();
            if responses.is_empty() {
                panic!("unexpected HTTP request to {url}");
            }
            responses.remove(0)
        }
    }

    fn sample_meta() -> LyricsMetadata {
        LyricsMetadata {
            title: Some("Midnight Echo".to_owned()),
            artist: Some("Fixture Band".to_owned()),
            album: Some("Lookup Sessions".to_owned()),
            duration_seconds: Some(30.2),
        }
    }

    fn json_ok(value: serde_json::Value) -> Result<HttpResponse, HttpFetchError> {
        Ok(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&value).unwrap(),
        })
    }

    fn not_found_response() -> Result<HttpResponse, HttpFetchError> {
        Ok(HttpResponse {
            status: 404,
            body: br#"{"code":404,"name":"TrackNotFound"}"#.to_vec(),
        })
    }

    #[test]
    fn url_validation_and_percent_encoding_cover_edge_cases() {
        assert_eq!(
            normalize_base_url("https://lrclib.net/").unwrap(),
            "https://lrclib.net"
        );
        assert_eq!(
            normalize_base_url(" http://127.0.0.1:8080/prefix/ ").unwrap(),
            "http://127.0.0.1:8080/prefix"
        );
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("ftp://lrclib.net").is_err());
        assert!(normalize_base_url("https://").is_err());
        assert!(normalize_base_url("https://lrclib.net?foo=bar").is_err());
        assert!(normalize_base_url("https://lrclib.net/a b").is_err());
        assert!(validate_timeout_ms(0).is_err());
        assert!(validate_timeout_ms(MAX_LRCLIB_TIMEOUT_MS + 1).is_err());
        assert_eq!(
            validate_timeout_ms(1500).unwrap(),
            Duration::from_millis(1500)
        );

        assert_eq!(
            percent_encode("A & B / Café?+100%"),
            "A%20%26%20B%20%2F%20Caf%C3%A9%3F%2B100%25"
        );
    }

    #[test]
    fn exact_synced_fetch_caches_and_subsequent_calls_hit_cache_without_network() {
        let dir = unique_temp_dir("okp-lrclib-exact-cache");
        let meta = sample_meta();
        let transport = StubTransport::new(vec![json_ok(serde_json::json!({
            "trackName": "Midnight Echo",
            "artistName": "Fixture Band",
            "albumName": "Lookup Sessions",
            "duration": 30.0,
            "instrumental": false,
            "syncedLyrics": "[00:01.00]First line\n[00:05.00]Second line\n",
            "plainLyrics": "First line\nSecond line\n"
        }))]);

        let cancel = AtomicBool::new(false);
        let policy = LyricsLookupPolicy {
            private_session: false,
            online_requested: true,
        };
        let resolved = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &cancel,
            &transport,
        );
        assert_eq!(resolved.status, ResolvedLyricsStatus::Synced);
        assert_eq!(resolved.origin, LyricsOrigin::LrclibExact);
        assert_eq!(resolved.document.lines.len(), 2);
        assert_eq!(resolved.active_index(1.5), Some(0));
        assert_eq!(resolved.active_index(5.5), Some(1));
        assert_eq!(transport.requests().len(), 1);
        assert!(transport.requests()[0].starts_with(
            "https://lrclib.net/api/get?artist_name=Fixture%20Band&track_name=Midnight%20Echo&album_name=Lookup%20Sessions&duration=30"
        ));

        // Re-opening resolves immediately from disk cache with zero network requests.
        let cached = resolve_local(None, &meta, Some(dir.path()));
        assert_eq!(cached.status, ResolvedLyricsStatus::Synced);
        assert_eq!(cached.origin, LyricsOrigin::Cache);
        assert_eq!(cached.document.lines.len(), 2);

        // Requesting online again also returns the cache hit without touching transport.
        let cached_online = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &cancel,
            &transport,
        );
        assert_eq!(cached_online.origin, LyricsOrigin::Cache);
        assert_eq!(transport.requests().len(), 1);
    }

    #[test]
    fn sidecar_wins_over_both_cache_and_network() {
        let dir = unique_temp_dir("okp-lrclib-sidecar-wins");
        let meta = sample_meta();
        let cache = LyricsCache::new(dir.path());
        assert!(cache.write(
            &meta,
            &CachedLyricsEntry {
                version: CACHE_ENTRY_VERSION,
                kind: CachedLyricsKind::Synced,
                text: Some("[00:01.00]From cache\n".to_owned()),
            },
        ));

        let audio = dir.path().join("track.mp3");
        fs::write(&audio, b"audio").unwrap();
        fs::write(dir.path().join("track.lrc"), "[00:01.00]From sidecar\n").unwrap();

        let transport = StubTransport::new(vec![]);
        let resolved = resolve_online(
            Some(&audio),
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            LyricsLookupPolicy {
                private_session: false,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &transport,
        );
        assert_eq!(resolved.status, ResolvedLyricsStatus::Synced);
        assert_eq!(resolved.origin, LyricsOrigin::Sidecar);
        assert_eq!(resolved.document.lines[0].text, "From sidecar");
        assert!(transport.requests().is_empty());
    }

    #[test]
    fn exact_404_falls_back_to_fuzzy_search_and_ranks_synced_and_closest_duration() {
        let dir = unique_temp_dir("okp-lrclib-fuzzy");
        let meta = sample_meta();
        let transport = StubTransport::new(vec![
            not_found_response(),
            json_ok(serde_json::json!([
                {
                    "trackName": "Midnight Echo",
                    "artistName": "Fixture Band",
                    "duration": 30.0,
                    "instrumental": false,
                    "syncedLyrics": null,
                    "plainLyrics": "Plain only"
                },
                {
                    "trackName": "Midnight Echo",
                    "artistName": "Fixture Band",
                    "duration": 45.0,
                    "instrumental": false,
                    "syncedLyrics": "[00:01.00]Farther duration synced"
                },
                {
                    "trackName": "Midnight Echo",
                    "artistName": "Fixture Band",
                    "duration": 31.0,
                    "instrumental": false,
                    "syncedLyrics": "[00:01.00]Closest duration synced"
                }
            ])),
        ]);

        let resolved = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            LyricsLookupPolicy {
                private_session: false,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &transport,
        );
        assert_eq!(resolved.status, ResolvedLyricsStatus::Synced);
        assert_eq!(resolved.origin, LyricsOrigin::LrclibSearch);
        assert_eq!(resolved.document.lines[0].text, "Closest duration synced");
        assert_eq!(transport.requests().len(), 2);
        assert!(transport.requests()[1].contains("/api/search?artist_name="));
    }

    #[test]
    fn instrumental_exact_hit_does_not_fallback_to_search_and_caches_honestly() {
        let dir = unique_temp_dir("okp-lrclib-instrumental");
        let meta = sample_meta();
        let transport = StubTransport::new(vec![json_ok(serde_json::json!({
            "trackName": "Midnight Echo",
            "artistName": "Fixture Band",
            "duration": 30.0,
            "instrumental": true,
            "syncedLyrics": null,
            "plainLyrics": null
        }))]);

        let resolved = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            LyricsLookupPolicy {
                private_session: false,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &transport,
        );
        assert_eq!(resolved.status, ResolvedLyricsStatus::Instrumental);
        assert_eq!(resolved.origin, LyricsOrigin::LrclibExact);
        assert_eq!(resolved.message, Some(LYRICS_INSTRUMENTAL_MESSAGE));
        assert!(resolved.document.is_empty());
        assert_eq!(transport.requests().len(), 1);

        let cached = resolve_local(None, &meta, Some(dir.path()));
        assert_eq!(cached.status, ResolvedLyricsStatus::Instrumental);
        assert_eq!(cached.origin, LyricsOrigin::Cache);
    }

    #[test]
    fn private_session_blocks_network_and_cache_writes_but_allows_existing_local_cache() {
        let dir = unique_temp_dir("okp-lrclib-private");
        let meta = sample_meta();
        let transport = StubTransport::new(vec![]);

        let blocked = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            LyricsLookupPolicy {
                private_session: true,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &transport,
        );
        assert_eq!(blocked.status, ResolvedLyricsStatus::Missing);
        assert_eq!(blocked.message, Some(LYRICS_PRIVATE_SESSION_MESSAGE));
        assert!(transport.requests().is_empty());
        assert!(!dir.path().join("lyrics").exists());

        // Pre-existing local cache still resolves read-only in a private session.
        assert!(LyricsCache::new(dir.path()).write(
            &meta,
            &CachedLyricsEntry {
                version: CACHE_ENTRY_VERSION,
                kind: CachedLyricsKind::Plain,
                text: Some("Already cached line".to_owned()),
            },
        ));
        let cached = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            LyricsLookupPolicy {
                private_session: true,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &transport,
        );
        assert_eq!(cached.status, ResolvedLyricsStatus::Plain);
        assert_eq!(cached.origin, LyricsOrigin::Cache);
        assert!(transport.requests().is_empty());
    }

    #[test]
    fn miss_timeout_error_and_cancellation_do_not_write_cache() {
        let dir = unique_temp_dir("okp-lrclib-errors");
        let meta = sample_meta();
        let policy = LyricsLookupPolicy {
            private_session: false,
            online_requested: true,
        };

        // Miss (404 + empty search)
        let miss_transport =
            StubTransport::new(vec![not_found_response(), json_ok(serde_json::json!([]))]);
        let miss = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &AtomicBool::new(false),
            &miss_transport,
        );
        assert_eq!(miss.status, ResolvedLyricsStatus::NotFound);
        assert_eq!(miss.message, Some(LYRICS_NOT_FOUND_MESSAGE));

        // Timeout
        let timeout_transport = StubTransport::new(vec![Err(HttpFetchError::Timeout)]);
        let timeout = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &AtomicBool::new(false),
            &timeout_transport,
        );
        assert_eq!(timeout.status, ResolvedLyricsStatus::Timeout);
        assert_eq!(timeout.message, Some(LYRICS_TIMEOUT_MESSAGE));

        // Server 500
        let err_transport = StubTransport::new(vec![Ok(HttpResponse {
            status: 500,
            body: b"internal error".to_vec(),
        })]);
        let err = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &AtomicBool::new(false),
            &err_transport,
        );
        assert_eq!(err.status, ResolvedLyricsStatus::Error);
        assert_eq!(err.message, Some(LYRICS_ERROR_MESSAGE));

        // Pre-cancelled
        let cancelled = resolve_online(
            None,
            &meta,
            Some(dir.path()),
            &LrcLibConfig::default(),
            policy,
            &AtomicBool::new(true),
            &StubTransport::new(vec![]),
        );
        assert_eq!(cancelled.status, ResolvedLyricsStatus::Cancelled);

        assert!(!dir.path().join("lyrics").exists());
    }

    #[test]
    fn ureq_transport_talks_to_loopback_fixture_and_sends_user_agent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_headers = Arc::new(Mutex::new(Vec::<String>::new()));
        let headers_for_server = Arc::clone(&captured_headers);

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" {
                    break;
                }
                headers_for_server
                    .lock()
                    .unwrap()
                    .push(line.trim().to_owned());
                line.clear();
            }
            let body = serde_json::json!({
                "trackName": "Midnight Echo",
                "artistName": "Fixture Band",
                "duration": 30.0,
                "instrumental": false,
                "syncedLyrics": "[00:02.00]Loopback synced line"
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let dir = unique_temp_dir("okp-lrclib-loopback");
        let resolved = resolve_online(
            None,
            &sample_meta(),
            Some(dir.path()),
            &LrcLibConfig {
                base_url: format!("http://{addr}"),
                timeout: Duration::from_secs(3),
            },
            LyricsLookupPolicy {
                private_session: false,
                online_requested: true,
            },
            &AtomicBool::new(false),
            &UreqLrcLibTransport,
        );
        handle.join().unwrap();

        assert_eq!(resolved.status, ResolvedLyricsStatus::Synced);
        assert_eq!(resolved.origin, LyricsOrigin::LrclibExact);
        assert_eq!(resolved.document.lines[0].text, "Loopback synced line");
        let headers = captured_headers.lock().unwrap();
        assert!(
            headers
                .iter()
                .any(|h| h.to_ascii_lowercase().starts_with("user-agent: ok player/")),
            "expected descriptive User-Agent header, got {headers:?}"
        );
    }

    use std::sync::Arc;
}
