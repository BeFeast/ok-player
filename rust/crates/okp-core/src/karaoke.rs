//! On-demand karaoke (Level 2 of the audio lyrics design): a client for a self-hosted stem
//! separation service, the job runner that drives one upload to finished stems, and the app
//! cache that makes the second request for the same file instant.
//!
//! The service contract (`POST /jobs/upload` multipart -> live events on `WS /ws/{id}`, or
//! `GET /jobs/{id}/status` polling when the socket is unavailable ->
//! `GET /share/{job_token}/{karaoke.mp3|vocals.mp3|lyrics.lrc}`, `POST /jobs/{id}/cancel`)
//! is the only thing this module knows about the service. The endpoint and the optional bearer
//! token are user settings; no host ships in the app. Every network call goes through
//! [`KaraokeTransport`], so tests never leave the machine.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::lrc::{self, LrcDocument};

mod upload;

/// Instrumental ("karaoke") stem name in the service's artifact allowlist.
pub const INSTRUMENTAL_ARTIFACT: &str = "karaoke.mp3";
/// Isolated vocals stem name.
pub const VOCALS_ARTIFACT: &str = "vocals.mp3";
/// Line-level synced lyrics.
pub const LYRICS_ARTIFACT: &str = "lyrics.lrc";
/// Plain lyrics text, used when the service has no synced sheet.
pub const PLAIN_LYRICS_ARTIFACT: &str = "lyrics.txt";
/// Title the engine gives the instrumental when it is added as an external audio track; the
/// session finds the track again by this title.
pub const INSTRUMENTAL_TRACK_TITLE: &str = "Karaoke instrumental";
/// Title the engine gives the vocals stem when it is added (unselected) for the vocal blend.
pub const VOCALS_TRACK_TITLE: &str = "Karaoke vocals";
/// Largest vocal blend level, in percent of the vocals stem's own loudness.
pub const MAX_VOCAL_LEVEL: u8 = 100;
/// Vocal blend level for the Solo preset (pure instrumental).
pub const SOLO_VOCAL_LEVEL: u8 = 0;
/// Vocal blend level for the Duet preset (instrumental with audible guide vocals).
pub const DUET_VOCAL_LEVEL: u8 = 35;
/// User agent for every request to the service.
pub const KARAOKE_USER_AGENT: &str = "OK Player karaoke";
/// How often a running job's status is polled.
pub const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Silence on the live progress socket after which the runner falls back to polling. The
/// service sends a heartbeat every 5 s while a job runs.
pub const LIVE_PROGRESS_STALL: Duration = Duration::from_secs(20);
/// Longest single wait for a live progress frame, so a cancel is noticed promptly.
pub const LIVE_PROGRESS_READ_SLICE: Duration = Duration::from_millis(250);
/// Timeout of connecting to and upgrading the live progress socket.
pub const LIVE_PROGRESS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one job may run on the service before the player gives up on it.
pub const JOB_DEADLINE: Duration = Duration::from_secs(20 * 60);
/// Consecutive failed status polls tolerated before the service counts as unreachable.
pub const MAX_STATUS_FAILURES: u32 = 5;
/// Largest stem download accepted (a stem of a long track is a few tens of MB).
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
/// Largest JSON or lyrics response accepted.
pub const MAX_JSON_BYTES: u64 = 2 * 1024 * 1024;
/// Timeout of a single status, cancel or lyrics request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How often a request that waits for its answer looks whether it is still wanted.
const CANCEL_LOOK: Duration = Duration::from_millis(100);
/// Extensions the service accepts for an upload.
pub const UPLOAD_EXTENSIONS: [&str; 5] = ["mp3", "m4a", "wav", "flac", "ogg"];

const CACHE_DIR: &str = "karaoke";
const MANIFEST: &str = "manifest.json";
const MANIFEST_VERSION: u32 = 1;

/// Normalize a configured service URL. `Ok(None)` for a blank value (karaoke not set up).
pub fn normalize_service_url(raw: &str) -> Result<Option<String>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or("Karaoke service URL must start with http:// or https://")?;
    if rest.trim_end_matches('/').is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err("Karaoke service URL needs a host");
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err("Karaoke service URL cannot carry a query or fragment");
    }
    Ok(Some(trimmed.trim_end_matches('/').to_owned()))
}

/// Endpoint and credentials of the karaoke service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KaraokeServiceConfig {
    /// Normalized base URL; `None` when karaoke is not set up.
    pub base_url: Option<String>,
    /// Optional bearer token.
    pub token: Option<String>,
}

impl KaraokeServiceConfig {
    #[must_use]
    pub fn new(base_url: Option<&str>, token: Option<&str>) -> Self {
        Self {
            base_url: base_url.and_then(|raw| normalize_service_url(raw).ok().flatten()),
            token: token
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_owned),
        }
    }

    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.base_url.is_some()
    }
}

/// How a settings save treats the stored bearer token (the shell never gets it back).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum KaraokeTokenEdit {
    /// Leave the stored token as it is.
    Keep {},
    /// Remove the stored token.
    Clear {},
    /// Store this token (trimmed; blank clears).
    Set { token: String },
}

/// True when the service accepts this file's extension for an upload.
#[must_use]
pub fn is_uploadable(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            UPLOAD_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

/// Cache key of one local media file: the path, size and modification time, so an edited or
/// replaced file never reuses old stems, and nothing has to read the whole file to look it up.
pub fn cache_key(path: &Path) -> io::Result<String> {
    let metadata = fs::metadata(path)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    hasher.update([0u8]);
    hasher.update(metadata.len().to_le_bytes());
    hasher.update([0u8]);
    hasher.update(modified.to_le_bytes());
    let digest = hasher.finalize();
    Ok(digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Finished, cached result of one karaoke job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KaraokeStems {
    pub instrumental: PathBuf,
    pub vocals: Option<PathBuf>,
    pub lyrics: Option<PathBuf>,
    pub job_id: Option<u64>,
}

impl KaraokeStems {
    /// Parsed synced or plain lyrics, when the job produced a usable sheet.
    #[must_use]
    pub fn lyrics_document(&self) -> Option<LrcDocument> {
        let path = self.lyrics.as_ref()?;
        let mut text = String::new();
        File::open(path)
            .ok()?
            .take(MAX_JSON_BYTES)
            .read_to_string(&mut text)
            .ok()?;
        let document = lrc::parse(Some(&text));
        (!document.is_empty()).then_some(document)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CacheManifest {
    version: u32,
    #[serde(default)]
    job_id: Option<u64>,
    vocals: bool,
    lyrics: bool,
}

/// Per-file stem cache under `<cache_root>/karaoke/<key>/`.
///
/// An entry is complete only when its manifest exists; it is written last and the entry
/// directory is renamed into place, so a crash mid-download never leaves a half entry.
#[derive(Clone, Debug)]
pub struct KaraokeCache {
    dir: PathBuf,
}

impl KaraokeCache {
    #[must_use]
    pub fn new(cache_root: &Path) -> Self {
        Self {
            dir: cache_root.join(CACHE_DIR),
        }
    }

    #[must_use]
    pub fn entry_dir(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    /// A complete cached entry for `key`, if any.
    #[must_use]
    pub fn read(&self, key: &str) -> Option<KaraokeStems> {
        let dir = self.entry_dir(key);
        let mut text = String::new();
        File::open(dir.join(MANIFEST))
            .ok()?
            .take(64 * 1024)
            .read_to_string(&mut text)
            .ok()?;
        let manifest: CacheManifest = serde_json::from_str(&text).ok()?;
        if manifest.version != MANIFEST_VERSION {
            return None;
        }
        let instrumental = dir.join(INSTRUMENTAL_ARTIFACT);
        if !instrumental.is_file() {
            return None;
        }
        let optional = |wanted: bool, name: &str| {
            let path = dir.join(name);
            (wanted && path.is_file()).then_some(path)
        };
        Some(KaraokeStems {
            instrumental,
            vocals: optional(manifest.vocals, VOCALS_ARTIFACT),
            lyrics: optional(manifest.lyrics, LYRICS_ARTIFACT),
            job_id: manifest.job_id,
        })
    }

    /// Whether a finished result is kept for `media` as the file is now.
    #[must_use]
    pub fn has(&self, media: &Path) -> bool {
        cache_key(media).is_ok_and(|key| self.read(&key).is_some())
    }

    /// Remove every finished result except those in the directories `keep` (a song that
    /// plays needs its stems), and what a crash left behind. Returns how many songs went.
    pub fn clear(&self, keep: &[PathBuf]) -> io::Result<usize> {
        self.remove_unfinished();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error),
        };
        let mut removed = 0;
        let mut failure = None;
        for entry in entries {
            let entry = entry?;
            let dir = entry.path();
            // A download that runs now is staged under a name with a dot.
            if entry.file_name().to_string_lossy().starts_with('.')
                || !entry.file_type()?.is_dir()
                || keep.contains(&dir)
            {
                continue;
            }
            // Without its manifest an entry does not count, should the rest be in use.
            let result = match fs::remove_file(dir.join(MANIFEST)) {
                Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
                _ => fs::remove_dir_all(&dir),
            };
            match result {
                Ok(()) => removed += 1,
                Err(error) => failure = Some(error),
            }
        }
        failure.map_or(Ok(removed), Err)
    }

    /// Remove downloads that a crash or a power cut interrupted. One that may still run, in
    /// this or another copy of the player, is younger than [`JOB_DEADLINE`] and stays.
    pub fn remove_unfinished(&self) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let stale = || {
                let modified = entry.metadata().and_then(|metadata| metadata.modified());
                modified.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > JOB_DEADLINE))
            };
            if name.starts_with('.') && name.ends_with(".part") && stale() {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    /// A fresh staging directory for one download.
    pub fn stage(&self, key: &str) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.dir)?;
        let staging = self
            .dir
            .join(format!(".{key}.{}.part", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&staging)?;
        Ok(staging)
    }

    /// Finish a staged download: write the manifest and move the entry into place.
    pub fn commit(
        &self,
        key: &str,
        staging: &Path,
        job_id: Option<u64>,
    ) -> io::Result<KaraokeStems> {
        let manifest = CacheManifest {
            version: MANIFEST_VERSION,
            job_id,
            vocals: staging.join(VOCALS_ARTIFACT).is_file(),
            lyrics: staging.join(LYRICS_ARTIFACT).is_file(),
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        fs::write(staging.join(MANIFEST), bytes)?;
        let target = self.entry_dir(key);
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        crate::managed_tools::rename_settled(staging, &target)?;
        self.read(key)
            .ok_or_else(|| io::Error::other("karaoke cache entry is incomplete"))
    }
}

/// Raw HTTP response of a [`KaraokeTransport`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KaraokeResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Transport-level failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Cancelled,
    Timeout,
    TooLarge,
    /// The service could not be reached at all (DNS, refused, reset).
    Network(String),
    /// A local file could not be read or written.
    Io(String),
}

/// An open live progress channel (the service's per-job WebSocket).
pub trait KaraokeEventStream: Send {
    /// The next text frame. `Ok(None)` when nothing arrived within `wait`; an error when the
    /// channel closed or broke.
    fn next_text(&mut self, wait: Duration) -> Result<Option<String>, TransportError>;
}

/// Injectable HTTP transport for the karaoke service.
pub trait KaraokeTransport: Send + Sync {
    /// Open the live progress channel at `url` (`ws://` or `wss://`), with the same bearer
    /// token as HTTP. Transports without live progress keep the default, and the runner polls.
    fn open_events(
        &self,
        url: &str,
        token: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<Box<dyn KaraokeEventStream>, TransportError> {
        let _ = (url, token, cancel);
        Err(TransportError::Network(
            "live progress is not available on this transport".to_owned(),
        ))
    }

    /// `POST` a multipart upload of `file` as field `file`, plus an optional `title` field.
    /// `progress(sent, total)` follows the request body bytes.
    fn upload(
        &self,
        url: &str,
        token: Option<&str>,
        file: &Path,
        title: Option<&str>,
        progress: &dyn Fn(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<KaraokeResponse, TransportError>;

    /// A small `GET` or `POST` (no body) returning at most [`MAX_JSON_BYTES`].
    fn request(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<KaraokeResponse, TransportError>;

    /// Stream a `GET` into `dest`. Returns the HTTP status; `dest` holds the body only on 200.
    fn download(
        &self,
        url: &str,
        token: Option<&str>,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<u16, TransportError>;
}

/// One multipart body: the title field, the file field header, the file bytes, the trailer.
struct MultipartBody {
    head: Vec<u8>,
    tail: Vec<u8>,
    file_len: u64,
}

impl MultipartBody {
    fn new(boundary: &str, file: &Path, file_len: u64, title: Option<&str>) -> Self {
        let mut head = Vec::new();
        if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
            let title: String = title
                .chars()
                .filter(|c| !matches!(c, '\r' | '\n'))
                .collect();
            head.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\n{title}\r\n"
                )
                .as_bytes(),
            );
        }
        // The service keeps only a sanitized name and checks its extension; a plain ASCII
        // name keeps the multipart header unambiguous whatever the real file is called.
        let ext = file
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("mp3")
            .to_ascii_lowercase();
        head.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"upload.{ext}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        let tail = format!("\r\n--{boundary}--\r\n").into_bytes();
        Self {
            head,
            tail,
            file_len,
        }
    }

    fn len(&self) -> u64 {
        self.head.len() as u64 + self.file_len + self.tail.len() as u64
    }
}

/// Reader over a multipart body that reports progress and stops on cancel.
struct ProgressReader<'a> {
    inner: Box<dyn Read + 'a>,
    sent: u64,
    total: u64,
    last_report: u64,
    progress: &'a dyn Fn(u64, u64),
    cancel: &'a AtomicBool,
}

impl Read for ProgressReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            // Not `Interrupted`: read loops retry that kind, which would ignore the cancel.
            return Err(io::Error::other("karaoke upload cancelled"));
        }
        let read = self.inner.read(buf)?;
        self.sent += read as u64;
        if read == 0 || self.sent - self.last_report >= 64 * 1024 || self.sent == self.total {
            self.last_report = self.sent;
            (self.progress)(self.sent, self.total);
        }
        Ok(read)
    }
}

fn is_loopback_url(url: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| {
            url.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(':') || rest.starts_with('/'))
        })
}

fn agent(url: &str, timeout: Option<Duration>) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_recv_response(timeout)
        .timeout_recv_body(timeout)
        .max_redirects(3)
        .http_status_as_error(false);
    if is_loopback_url(url) {
        config = config.proxy(None);
    }
    ureq::Agent::new_with_config(config.build())
}

fn map_ureq(error: &ureq::Error, cancel: &AtomicBool) -> TransportError {
    if cancel.load(Ordering::Acquire) {
        TransportError::Cancelled
    } else if matches!(error, ureq::Error::Timeout(_)) {
        TransportError::Timeout
    } else {
        TransportError::Network(match error {
            ureq::Error::Io(error) => connection_failure(error),
            ureq::Error::HostNotFound => "There is no server with this name".to_owned(),
            other => other.to_string(),
        })
    }
}

/// Why nothing came from the service, for the viewer. What the system says of it is for developers.
fn connection_failure(error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::ConnectionRefused => "Nothing answers at this address".to_owned(),
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof => "The service closed the connection".to_owned(),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::NetworkDown => {
            "There is no connection to this address".to_owned()
        }
        _ => error.to_string(), // a certificate, for one, which only its own words explain
    }
}

fn read_limited(
    reader: &mut dyn Read,
    limit: u64,
    cancel: &AtomicBool,
    sink: &mut dyn Write,
) -> Result<(), TransportError> {
    let mut chunk = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                total += read as u64;
                if total > limit {
                    return Err(TransportError::TooLarge);
                }
                sink.write_all(&chunk[..read])
                    .map_err(|error| TransportError::Io(error.to_string()))?;
            }
            Err(error) if error.kind() == ErrorKind::TimedOut => {
                return Err(TransportError::Timeout);
            }
            Err(error) => {
                if cancel.load(Ordering::Acquire) {
                    return Err(TransportError::Cancelled);
                }
                return Err(TransportError::Network(connection_failure(&error)));
            }
        }
    }
}

/// Production transport backed by `ureq`.
#[derive(Debug, Default)]
pub struct UreqKaraokeTransport;

impl UreqKaraokeTransport {
    fn finish(
        response: ureq::http::Response<ureq::Body>,
        cancel: &AtomicBool,
    ) -> Result<KaraokeResponse, TransportError> {
        let status = response.status().as_u16();
        let mut body = Vec::new();
        read_limited(
            &mut response.into_body().into_reader(),
            MAX_JSON_BYTES,
            cancel,
            &mut body,
        )?;
        Ok(KaraokeResponse { status, body })
    }
}

type LiveSocket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// The live progress socket of [`UreqKaraokeTransport`].
struct LiveEvents {
    socket: LiveSocket,
}

impl LiveEvents {
    fn tcp(&self) -> &TcpStream {
        match self.socket.get_ref() {
            tungstenite::stream::MaybeTlsStream::Rustls(stream) => &stream.sock,
            tungstenite::stream::MaybeTlsStream::Plain(stream) => stream,
            _ => unreachable!("only plain and rustls sockets are opened"),
        }
    }
}

// A signal can interrupt a healthy socket, even partway through a frame. Keep
// the same WebSocket and the original wait budget so cancellation stays prompt.
fn read_live_message(
    wait: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut read: impl FnMut(Duration) -> tungstenite::Result<tungstenite::Message>,
) -> tungstenite::Result<tungstenite::Message> {
    let mut remaining = wait.max(Duration::from_millis(1));
    loop {
        match read(remaining) {
            Err(tungstenite::Error::Io(error)) if error.kind() == ErrorKind::Interrupted => {
                remaining = wait.saturating_sub(elapsed());
                if remaining.is_zero() {
                    return Err(io::Error::from(ErrorKind::TimedOut).into());
                }
            }
            result => return result,
        }
    }
}

impl KaraokeEventStream for LiveEvents {
    fn next_text(&mut self, wait: Duration) -> Result<Option<String>, TransportError> {
        use tungstenite::{Error, Message};
        let started = Instant::now();
        let message = read_live_message(
            wait,
            || started.elapsed(),
            |remaining| {
                self.tcp().set_read_timeout(Some(remaining))?;
                self.socket.read()
            },
        );
        match message {
            Ok(Message::Text(text)) => Ok(Some(text.as_str().to_owned())),
            // Not part of the service's vocabulary: the caller treats it as a mismatch.
            Ok(Message::Binary(_)) => Ok(Some(String::new())),
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => Ok(None),
            Ok(Message::Close(_)) | Err(Error::ConnectionClosed | Error::AlreadyClosed) => Err(
                TransportError::Network("the service closed the live progress socket".to_owned()),
            ),
            Err(Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                Ok(None)
            }
            Err(error) => Err(TransportError::Network(error.to_string())),
        }
    }
}

impl Drop for LiveEvents {
    fn drop(&mut self) {
        let _ = self
            .tcp()
            .set_write_timeout(Some(Duration::from_millis(500)));
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

fn open_live_socket(url: &str, token: Option<&str>) -> Result<LiveEvents, TransportError> {
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::header::{AUTHORIZATION, HeaderValue, USER_AGENT};

    let network = |detail: String| TransportError::Network(detail);
    let mut request = url
        .into_client_request()
        .map_err(|error| network(error.to_string()))?;
    let headers = request.headers_mut();
    headers.insert(USER_AGENT, HeaderValue::from_static(KARAOKE_USER_AGENT));
    if let Some(token) = token {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| network("the token cannot be sent in a header".to_owned()))?;
        headers.insert(AUTHORIZATION, value);
    }
    let uri = request.uri();
    let secure = uri.scheme_str() == Some("wss");
    let host = uri
        .host()
        .ok_or_else(|| network("no host in the live progress URL".to_owned()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let mut last = network(format!("{host} did not resolve"));
    let mut connected = None;
    for address in (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| network(error.to_string()))?
    {
        match TcpStream::connect_timeout(&address, LIVE_PROGRESS_CONNECT_TIMEOUT) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(error) if error.kind() == ErrorKind::TimedOut => last = TransportError::Timeout,
            Err(error) => last = network(error.to_string()),
        }
    }
    let stream = connected.ok_or(last)?;
    let _ = stream.set_nodelay(true);
    stream
        .set_read_timeout(Some(LIVE_PROGRESS_CONNECT_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(LIVE_PROGRESS_CONNECT_TIMEOUT)))
        .map_err(|error| network(error.to_string()))?;
    let (socket, _response) = tungstenite::client_tls_with_config(request, stream, None, None)
        .map_err(|error| match error {
            tungstenite::HandshakeError::Interrupted(_) => TransportError::Timeout,
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response)) => network(
                format!("upgrade refused with HTTP {}", response.status().as_u16()),
            ),
            tungstenite::HandshakeError::Failure(error) => network(error.to_string()),
        })?;
    Ok(LiveEvents { socket })
}

/// Wait for `ask` no longer than somebody wants its answer. A service may be silent for many
/// seconds, and a job that is cancelled meanwhile, as the player closes, has to tell it at
/// once. What it still says then is dropped.
///
/// `start` runs the question on a thread of its own. When it cannot, the question is asked
/// here, and a cancel waits for its answer.
fn while_wanted<T: Send + 'static>(
    cancel: &AtomicBool,
    start: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    ask: impl Fn() -> Result<T, TransportError> + Send + Sync + 'static,
) -> Result<T, TransportError> {
    let ask = Arc::new(ask);
    let (tell, told) = mpsc::channel();
    let aside = Arc::clone(&ask);
    let answer = if start(Box::new(move || drop(tell.send(aside())))) {
        loop {
            match told.recv_timeout(CANCEL_LOOK) {
                Ok(answer) => break answer,
                Err(_) if cancel.load(Ordering::Acquire) => break Err(TransportError::Cancelled),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(TransportError::Network("the request broke off".to_owned()));
                }
            }
        }
    } else {
        ask()
    };
    if cancel.load(Ordering::Acquire) {
        return Err(TransportError::Cancelled);
    }
    answer
}

fn on_its_own_thread(ask: Box<dyn FnOnce() + Send>) -> bool {
    std::thread::Builder::new()
        .name("okp-karaoke-request".to_owned())
        .spawn(ask)
        .is_ok()
}

/// A small request, without a look at any cancel: [`while_wanted`] has that.
fn exchange(post: bool, url: &str, token: Option<&str>) -> Result<KaraokeResponse, TransportError> {
    let agent = agent(url, Some(REQUEST_TIMEOUT));
    let auth = token.map(|token| format!("Bearer {token}"));
    let result = if post {
        let mut request = agent
            .post(url)
            .header("User-Agent", KARAOKE_USER_AGENT)
            .header("Accept", "application/json");
        if let Some(auth) = &auth {
            request = request.header("Authorization", auth);
        }
        request.send_empty()
    } else {
        let mut request = agent
            .get(url)
            .header("User-Agent", KARAOKE_USER_AGENT)
            .header("Accept", "application/json");
        if let Some(auth) = &auth {
            request = request.header("Authorization", auth);
        }
        request.call()
    };
    let wanted = AtomicBool::new(false);
    let response = result.map_err(|error| map_ureq(&error, &wanted))?;
    UreqKaraokeTransport::finish(response, &wanted)
}

impl KaraokeTransport for UreqKaraokeTransport {
    fn open_events(
        &self,
        url: &str,
        token: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<Box<dyn KaraokeEventStream>, TransportError> {
        if cancel.load(Ordering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        let (url, token) = (url.to_owned(), token.map(str::to_owned));
        while_wanted(cancel, on_its_own_thread, move || {
            open_live_socket(&url, token.as_deref())
        })
        .map(|events| Box::new(events) as Box<dyn KaraokeEventStream>)
    }

    fn upload(
        &self,
        url: &str,
        token: Option<&str>,
        file: &Path,
        title: Option<&str>,
        progress: &dyn Fn(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<KaraokeResponse, TransportError> {
        let handle = File::open(file).map_err(|error| TransportError::Io(error.to_string()))?;
        let file_len = handle
            .metadata()
            .map_err(|error| TransportError::Io(error.to_string()))?
            .len();
        let boundary = format!("okp-karaoke-{}", uuid::Uuid::new_v4().simple());
        let body = MultipartBody::new(&boundary, file, file_len, title);
        let total = body.len();
        let mut reader = ProgressReader {
            inner: Box::new(
                io::Cursor::new(body.head.clone())
                    .chain(handle.take(file_len))
                    .chain(io::Cursor::new(body.tail.clone())),
            ),
            sent: 0,
            total,
            last_report: 0,
            progress,
            cancel,
        };
        progress(0, total);
        // The service writes the upload to its store before it answers, so the response
        // may take a while after the last byte; the connect timeout still fails fast.
        let mut request = agent(url, Some(Duration::from_secs(300)))
            .post(url)
            .header("User-Agent", KARAOKE_USER_AGENT)
            .header("Accept", "application/json")
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("Content-Length", total.to_string());
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let response = request
            .send(ureq::SendBody::from_reader(&mut reader))
            .map_err(|error| map_ureq(&error, cancel))?;
        // The service has made a job by now. Read which one even after a cancel, or nobody
        // could tell the service to stop it.
        Self::finish(response, &AtomicBool::new(false))
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<KaraokeResponse, TransportError> {
        if cancel.load(Ordering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        // The one that asks for something to be done is not dropped halfway.
        if method.eq_ignore_ascii_case("POST") {
            return exchange(true, url, token);
        }
        let (url, token) = (url.to_owned(), token.map(str::to_owned));
        while_wanted(cancel, on_its_own_thread, move || {
            exchange(false, &url, token.as_deref())
        })
    }

    fn download(
        &self,
        url: &str,
        token: Option<&str>,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<u16, TransportError> {
        if cancel.load(Ordering::Acquire) {
            return Err(TransportError::Cancelled);
        }
        let mut request = agent(url, Some(Duration::from_secs(60)))
            .get(url)
            .header("User-Agent", KARAOKE_USER_AGENT);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let response = request.call().map_err(|error| map_ureq(&error, cancel))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Ok(status);
        }
        let mut out = File::create(dest).map_err(|error| TransportError::Io(error.to_string()))?;
        let result = read_limited(
            &mut response.into_body().into_reader(),
            MAX_ARTIFACT_BYTES,
            cancel,
            &mut out,
        );
        if result.is_err() {
            drop(out);
            let _ = fs::remove_file(dest);
        }
        result.map(|()| status)
    }
}

/// Status of a job on the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeJobStatus {
    Queued,
    Downloading,
    Separating,
    Transcribing,
    /// Sent only on the live channel, between the GPU work and completion.
    Finalizing,
    Completed,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

impl KaraokeJobStatus {
    /// Short user-facing stage text.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Waiting in the service queue",
            Self::Downloading => "Preparing the upload",
            Self::Separating => "Separating vocals and instruments",
            Self::Transcribing => "Syncing lyrics",
            Self::Finalizing => "Finishing up",
            Self::Completed => "Finished",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Unknown => "Working",
        }
    }
}

/// The part of the service's job projection the player reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KaraokeJob {
    pub id: u64,
    pub job_token: String,
    pub status: KaraokeJobStatus,
    #[serde(default)]
    pub progress: Option<i64>,
    #[serde(default)]
    pub stage_note: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Parse a job projection.
pub fn parse_job(body: &[u8]) -> Result<KaraokeJob, KaraokeFailure> {
    let job: KaraokeJob = serde_json::from_slice(body).map_err(|_| {
        KaraokeFailure::Protocol("The karaoke service sent an unreadable job".to_owned())
    })?;
    if job.job_token.is_empty()
        || job.job_token.contains('/')
        || job.job_token.contains('?')
        || job.job_token.contains('#')
    {
        return Err(KaraokeFailure::Protocol(
            "The karaoke service sent an invalid job token".to_owned(),
        ));
    }
    Ok(job)
}

/// Progress of a running job, reported to the session as it happens.
#[derive(Debug, Clone, PartialEq)]
pub enum KaraokeProgress {
    PreparingAudio,
    Uploading {
        sent: u64,
        total: u64,
    },
    Processing {
        job_id: u64,
        status: KaraokeJobStatus,
        percent: Option<u8>,
        note: Option<String>,
    },
    Downloading {
        job_id: u64,
    },
}

/// Why a job did not produce stems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KaraokeFailure {
    /// A cache-only open could no longer find a complete result for this file.
    CacheMiss,
    NotConfigured,
    /// Private Session: nothing may be uploaded or cached.
    Private,
    Unsupported,
    Unreachable(String),
    Unauthorized,
    TooLarge,
    Preparation(&'static str),
    JobFailed(String),
    Protocol(String),
    Io(String),
    TimedOut,
    Cancelled,
}

impl KaraokeFailure {
    /// Headline for the shell.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::CacheMiss => "Cached karaoke is no longer available",
            Self::NotConfigured => "Karaoke service is not set up",
            Self::Private => "Karaoke is off in a Private Session",
            Self::Unsupported => "This file type cannot be sent for karaoke",
            Self::Unreachable(_) => "Karaoke service is unreachable",
            Self::Unauthorized => "Karaoke service refused access",
            Self::TooLarge => "This file is too large for the karaoke service",
            Self::Preparation(message) => message,
            Self::JobFailed(_) => "Karaoke job failed",
            Self::Protocol(_) => "Karaoke service sent an unexpected reply",
            Self::Io(_) => "Could not save the karaoke tracks",
            Self::TimedOut => "Karaoke job took too long",
            Self::Cancelled => "Karaoke cancelled",
        }
    }

    /// Secondary detail for the shell.
    #[must_use]
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::NotConfigured => {
                Some("Enter its address in Settings, under Karaoke Service".to_owned())
            }
            Self::Private => Some("Nothing is uploaded while the session is private".to_owned()),
            Self::Unsupported => Some(format!("Supported: {}", UPLOAD_EXTENSIONS.join(", "))),
            Self::Unauthorized => Some("Check the karaoke service token".to_owned()),
            Self::Unreachable(detail)
            | Self::JobFailed(detail)
            | Self::Protocol(detail)
            | Self::Io(detail) => (!detail.is_empty()).then(|| detail.clone()),
            Self::CacheMiss
            | Self::TooLarge
            | Self::Preparation(_)
            | Self::TimedOut
            | Self::Cancelled => None,
        }
    }
}

fn http_failure(status: u16, body: &[u8]) -> KaraokeFailure {
    match status {
        401 | 403 => KaraokeFailure::Unauthorized,
        413 => KaraokeFailure::TooLarge,
        415 => KaraokeFailure::Unsupported,
        _ => {
            let detail = serde_json::from_slice::<serde_json::Value>(body)
                .ok()
                .and_then(|value| {
                    value
                        .get("detail")
                        .and_then(|d| d.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            KaraokeFailure::Protocol(if detail.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {detail}")
            })
        }
    }
}

fn transport_failure(error: TransportError) -> KaraokeFailure {
    match error {
        TransportError::Cancelled => KaraokeFailure::Cancelled,
        TransportError::Timeout => {
            KaraokeFailure::Unreachable("The service did not answer in time".to_owned())
        }
        TransportError::TooLarge => {
            KaraokeFailure::Protocol("The service sent too much data".to_owned())
        }
        TransportError::Network(detail) => KaraokeFailure::Unreachable(detail),
        TransportError::Io(detail) => KaraokeFailure::Io(detail),
    }
}

/// Path of the service's caller-identity endpoint, used by the connection test.
pub const IDENTITY_PATH: &str = "/me";

/// How the service identified the caller (`GET /me` -> `state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeAuthMode {
    /// The service trusts the caller's network; no token was needed.
    TrustedLan,
    /// The configured service token was accepted.
    MachineBearer,
    /// A personal token minted for one user was accepted.
    ExtensionToken,
    /// A signed-in user session.
    ClerkUser,
    /// The service answered without an identity.
    Public,
    /// A state this client does not know yet.
    #[serde(other)]
    Other,
}

impl KaraokeAuthMode {
    /// Short label for the shell.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TrustedLan => "Trusted network",
            Self::MachineBearer => "Service token",
            Self::ExtensionToken => "Personal token",
            Self::ClerkUser => "Signed-in user",
            Self::Public => "No sign-in",
            Self::Other => "Signed in",
        }
    }
}

/// Outcome of a connection test against the karaoke service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KaraokeConnection {
    /// No service URL is configured.
    NotSetUp,
    /// The service answered `/me` and said how it identified the caller.
    Connected { auth: KaraokeAuthMode },
    /// Nothing answered (DNS, refused, timeout).
    Unreachable(String),
    /// The service answered 401/403: a token is missing or wrong.
    Unauthorized,
    /// Something answered, but not like the karaoke service.
    Unexpected(String),
}

impl KaraokeConnection {
    /// Headline for the shell.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotSetUp => "Karaoke service is not set up".to_owned(),
            Self::Connected { auth } => format!("Connected · {}", auth.label()),
            Self::Unreachable(_) => "Karaoke service is unreachable".to_owned(),
            Self::Unauthorized => "Karaoke service refused access".to_owned(),
            Self::Unexpected(_) => "This address did not answer like a karaoke service".to_owned(),
        }
    }

    /// Secondary detail for the shell.
    #[must_use]
    pub fn detail(&self, has_token: bool) -> Option<String> {
        match self {
            Self::NotSetUp => Some("Enter the service URL to turn karaoke on".to_owned()),
            Self::Connected { .. } => None,
            Self::Unauthorized => Some(if has_token {
                "The service did not accept this token".to_owned()
            } else {
                "This network is not trusted by the service: add a service token".to_owned()
            }),
            Self::Unreachable(detail) | Self::Unexpected(detail) => {
                (!detail.is_empty()).then(|| detail.clone())
            }
        }
    }
}

#[derive(Deserialize)]
struct Identity {
    state: KaraokeAuthMode,
}

/// Ask the service who we are (`GET {base}/me`) with the configured token. Never uploads.
pub fn check_service(
    config: &KaraokeServiceConfig,
    transport: &dyn KaraokeTransport,
    cancel: &AtomicBool,
) -> KaraokeConnection {
    let Some(base) = config.base_url.as_deref() else {
        return KaraokeConnection::NotSetUp;
    };
    let url = format!("{base}{IDENTITY_PATH}");
    match transport.request("GET", &url, config.token.as_deref(), cancel) {
        Ok(response) if response.status == 200 => {
            match serde_json::from_slice::<Identity>(&response.body) {
                Ok(identity) => KaraokeConnection::Connected {
                    auth: identity.state,
                },
                Err(_) => KaraokeConnection::Unexpected(
                    "The reply carries no karaoke service identity".to_owned(),
                ),
            }
        }
        Ok(response) => match http_failure(response.status, &response.body) {
            KaraokeFailure::Unauthorized => KaraokeConnection::Unauthorized,
            KaraokeFailure::Protocol(detail) => KaraokeConnection::Unexpected(detail),
            other => KaraokeConnection::Unexpected(format!(
                "HTTP {}: {}",
                response.status,
                other.message()
            )),
        },
        Err(error) => match transport_failure(error) {
            KaraokeFailure::Unreachable(detail) => KaraokeConnection::Unreachable(detail),
            KaraokeFailure::Cancelled => {
                KaraokeConnection::Unreachable("The test was cancelled".to_owned())
            }
            other => KaraokeConnection::Unexpected(other.detail().unwrap_or_default()),
        },
    }
}

/// The audio the engine's filter graph (mpv `lavfi-complex`) plays while karaoke owns it.
///
/// Once a file has entered the graph it stays there until the next file: mpv cannot hand
/// playback back from `lavfi-complex` to a plain `aid` without dropping the audio (measured
/// on mpv 0.41: `aid` stays `no` and the file ends), so the original and the bare
/// instrumental are played through a one-input graph too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KaraokeAudioGraph {
    /// One audio track as is (the file's own audio, or the instrumental at level 0).
    Single { track: i64 },
    /// The instrumental with the vocals stem mixed over it at `level` percent (1..=100).
    Blend {
        instrumental: i64,
        vocals: i64,
        level: u8,
    },
}

impl KaraokeAudioGraph {
    /// The mpv `lavfi-complex` value. The vocals stem is scaled linearly (100 = the stem's own
    /// loudness, so instrumental + vocals at 100 is close to the original mix); `normalize=0`
    /// keeps `amix` from halving the instrumental, `duration=first` ends with the instrumental.
    #[must_use]
    pub fn lavfi(&self) -> String {
        match *self {
            Self::Single { track } => format!("[aid{track}]anull[ao]"),
            Self::Blend {
                instrumental,
                vocals,
                level,
            } => {
                let level = level.min(MAX_VOCAL_LEVEL);
                format!(
                    "[aid{vocals}]volume={}.{:02}[vocals];[aid{instrumental}][vocals]amix=inputs=2:normalize=0:duration=first[ao]",
                    level / 100,
                    level % 100
                )
            }
        }
    }
}

/// A token as the shell may show it back: never more than its last four characters.
#[must_use]
pub fn token_hint(token: &str) -> String {
    let chars: Vec<char> = token.trim().chars().collect();
    if chars.len() < 16 {
        return "••••".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("••••{tail}")
}

/// Everything one job run needs.
pub struct KaraokeJobRequest<'a> {
    pub media: &'a Path,
    pub title: Option<&'a str>,
    pub config: &'a KaraokeServiceConfig,
    pub cache: &'a KaraokeCache,
    pub cache_key: &'a str,
    /// When false (Private Session) nothing is uploaded and nothing is cached; only an
    /// existing cache entry can be used.
    pub allow_network: bool,
    /// The FFmpeg that makes a smaller copy of a large file; `None` looks for one on `PATH`.
    pub ffmpeg: Option<&'a Path>,
}

/// Run one karaoke job to cached stems: cache hit, else upload, poll, download.
///
/// `sleep` waits between status polls (tests pass a no-op). On cancel the remote job is
/// cancelled best-effort and the staging directory is removed.
pub fn run_job(
    request: &KaraokeJobRequest<'_>,
    transport: &dyn KaraokeTransport,
    cancel: &AtomicBool,
    sleep: &dyn Fn(Duration),
    progress: &dyn Fn(KaraokeProgress),
) -> Result<KaraokeStems, KaraokeFailure> {
    if let Some(stems) = request.cache.read(request.cache_key) {
        return Ok(stems);
    }
    if !request.allow_network {
        return Err(KaraokeFailure::Private);
    }
    let Some(base) = request.config.base_url.as_deref() else {
        return Err(KaraokeFailure::NotConfigured);
    };
    if !is_uploadable(request.media) {
        return Err(KaraokeFailure::Unsupported);
    }
    let token = request.config.token.as_deref();

    let uploaded = upload::send(request.media, request.ffmpeg, cancel, progress, |file| {
        transport
            .upload(
                &format!("{base}/jobs/upload"),
                token,
                file,
                request.title,
                &|sent, total| progress(KaraokeProgress::Uploading { sent, total }),
                cancel,
            )
            .map_err(transport_failure)
    })?;
    if !(200..300).contains(&uploaded.status) {
        return Err(http_failure(uploaded.status, &uploaded.body));
    }
    let mut job = parse_job(&uploaded.body)?;
    let started = Instant::now();
    let mut failures = 0u32;
    let mut live = open_live_progress(base, token, &job, transport, cancel);
    loop {
        if cancel.load(Ordering::Acquire) {
            cancel_remote(base, token, job.id, transport);
            return Err(KaraokeFailure::Cancelled);
        }
        progress(KaraokeProgress::Processing {
            job_id: job.id,
            status: job.status,
            percent: job.progress.map(|p| p.clamp(0, 100) as u8),
            note: job.stage_note.clone(),
        });
        match job.status {
            KaraokeJobStatus::Completed => break,
            KaraokeJobStatus::Failed => {
                return Err(KaraokeFailure::JobFailed(
                    job.error.clone().unwrap_or_default(),
                ));
            }
            KaraokeJobStatus::Cancelled => return Err(KaraokeFailure::Cancelled),
            _ => {}
        }
        if started.elapsed() > JOB_DEADLINE {
            cancel_remote(base, token, job.id, transport);
            return Err(KaraokeFailure::TimedOut);
        }
        if let Some(stream) = live.as_mut() {
            match await_live_event(stream.as_mut(), &mut job, cancel, started) {
                LiveStep::Changed => continue,
                LiveStep::Fallback(reason) => {
                    eprintln!(
                        "Karaoke live progress for job {} unavailable ({reason}); polling the job status every {} s",
                        job.id,
                        STATUS_POLL_INTERVAL.as_secs()
                    );
                    live = None;
                }
            }
        }
        sleep(STATUS_POLL_INTERVAL);
        match transport.request(
            "GET",
            &format!("{base}/jobs/{}/status", job.id),
            token,
            cancel,
        ) {
            Ok(response) if response.status == 200 => {
                failures = 0;
                job = parse_job(&response.body)?;
            }
            Ok(response) if matches!(response.status, 401 | 403 | 404) => {
                return Err(http_failure(response.status, &response.body));
            }
            Err(TransportError::Cancelled) => continue,
            Ok(_) | Err(_) => {
                failures += 1;
                if failures >= MAX_STATUS_FAILURES {
                    // Nobody will fetch the result. The service may be only too slow to answer.
                    cancel_remote(base, token, job.id, transport);
                    return Err(KaraokeFailure::Unreachable(
                        "The service stopped answering while the job was running".to_owned(),
                    ));
                }
            }
        }
    }

    progress(KaraokeProgress::Downloading { job_id: job.id });
    let staging = request
        .cache
        .stage(request.cache_key)
        .map_err(|error| KaraokeFailure::Io(error.to_string()))?;
    let result = download_stems(base, token, &job, &staging, transport, cancel).and_then(|()| {
        request
            .cache
            .commit(request.cache_key, &staging, Some(job.id))
            .map_err(|error| KaraokeFailure::Io(error.to_string()))
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// The service's live progress URL for a job (`http` -> `ws`, `https` -> `wss`).
fn live_progress_url(base: &str, job_id: u64) -> Option<String> {
    let rest = base
        .strip_prefix("https://")
        .map(|rest| ("wss://", rest))
        .or_else(|| base.strip_prefix("http://").map(|rest| ("ws://", rest)))?;
    Some(format!("{}{}/ws/{job_id}", rest.0, rest.1))
}

/// Open the job's live progress socket, or `None` (one log line) to poll instead.
fn open_live_progress(
    base: &str,
    token: Option<&str>,
    job: &KaraokeJob,
    transport: &dyn KaraokeTransport,
    cancel: &AtomicBool,
) -> Option<Box<dyn KaraokeEventStream>> {
    if matches!(
        job.status,
        KaraokeJobStatus::Completed | KaraokeJobStatus::Failed | KaraokeJobStatus::Cancelled
    ) {
        return None;
    }
    let url = live_progress_url(base, job.id)?;
    match transport.open_events(&url, token, cancel) {
        Ok(stream) => Some(stream),
        Err(TransportError::Cancelled) => None,
        Err(error) => {
            let reason = match error {
                TransportError::Network(detail) | TransportError::Io(detail) => detail,
                other => format!("{other:?}"),
            };
            eprintln!(
                "Karaoke live progress for job {} unavailable ({reason}); polling the job status every {} s",
                job.id,
                STATUS_POLL_INTERVAL.as_secs()
            );
            None
        }
    }
}

enum LiveStep {
    /// The job changed, or the runner must look at cancel or the deadline.
    Changed,
    /// The socket broke, went silent or spoke another protocol: poll instead.
    Fallback(String),
}

/// One event of the service's live progress vocabulary (`stage_change`, `heartbeat`,
/// `cost_update`, `error`).
#[derive(Deserialize)]
struct LiveEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    job_id: Option<u64>,
    #[serde(default)]
    status: Option<KaraokeJobStatus>,
    #[serde(default)]
    progress: Option<i64>,
    #[serde(default)]
    stage_note: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Apply one live frame to `job`. `Ok(true)` when the job changed; `Err` on a frame that does
/// not follow the protocol (or an `error` event, such as a job the socket may not see).
fn apply_live_event(text: &str, job: &mut KaraokeJob) -> Result<bool, String> {
    let event: LiveEvent = serde_json::from_str(text)
        .map_err(|_| "the service sent an unreadable progress frame".to_owned())?;
    if event.job_id.is_some_and(|id| id != job.id) {
        return Ok(false);
    }
    match event.kind.as_str() {
        "stage_change" | "heartbeat" => {
            let status = event
                .status
                .ok_or_else(|| format!("a {} frame without a status", event.kind))?;
            let before = (job.status, job.progress, job.stage_note.clone());
            job.status = status;
            if event.progress.is_some() {
                job.progress = event.progress;
            }
            if event.kind == "stage_change" {
                job.stage_note = event.stage_note;
                job.error = event.error;
            }
            Ok(before != (job.status, job.progress, job.stage_note.clone()))
        }
        "error" => Err(format!(
            "the service reported: {}",
            event.error.unwrap_or_default()
        )),
        _ => Ok(false),
    }
}

/// Wait for the next live change of `job`, falling back when the socket fails.
fn await_live_event(
    stream: &mut dyn KaraokeEventStream,
    job: &mut KaraokeJob,
    cancel: &AtomicBool,
    started: Instant,
) -> LiveStep {
    let mut last_frame = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || started.elapsed() > JOB_DEADLINE {
            return LiveStep::Changed;
        }
        match stream.next_text(LIVE_PROGRESS_READ_SLICE) {
            Ok(None) => {
                if last_frame.elapsed() > LIVE_PROGRESS_STALL {
                    return LiveStep::Fallback(format!(
                        "no event for {} s",
                        LIVE_PROGRESS_STALL.as_secs()
                    ));
                }
            }
            Ok(Some(text)) => {
                last_frame = Instant::now();
                match apply_live_event(&text, job) {
                    Ok(true) => return LiveStep::Changed,
                    Ok(false) => {}
                    Err(reason) => return LiveStep::Fallback(reason),
                }
            }
            Err(TransportError::Cancelled) => return LiveStep::Changed,
            Err(TransportError::Network(detail) | TransportError::Io(detail)) => {
                return LiveStep::Fallback(detail);
            }
            Err(other) => return LiveStep::Fallback(format!("{other:?}")),
        }
    }
}

fn download_stems(
    base: &str,
    token: Option<&str>,
    job: &KaraokeJob,
    staging: &Path,
    transport: &dyn KaraokeTransport,
    cancel: &AtomicBool,
) -> Result<(), KaraokeFailure> {
    let url = |name: &str| format!("{base}/share/{}/{name}", job.job_token);
    let status = transport
        .download(
            &url(INSTRUMENTAL_ARTIFACT),
            token,
            &staging.join(INSTRUMENTAL_ARTIFACT),
            cancel,
        )
        .map_err(transport_failure)?;
    if status != 200 {
        return Err(if status == 404 {
            KaraokeFailure::Protocol("The service has no instrumental for this job".to_owned())
        } else {
            http_failure(status, &[])
        });
    }
    // Synced lyrics when the service has them, else its plain text (shown unsynced), then
    // the vocals stem; each is optional.
    let fetches = [
        (LYRICS_ARTIFACT, LYRICS_ARTIFACT),
        (PLAIN_LYRICS_ARTIFACT, LYRICS_ARTIFACT),
        (VOCALS_ARTIFACT, VOCALS_ARTIFACT),
    ];
    for (artifact, file) in fetches {
        let dest = staging.join(file);
        if dest.is_file() {
            continue;
        }
        match transport.download(&url(artifact), token, &dest, cancel) {
            Ok(200) => {}
            Ok(_) => {
                let _ = fs::remove_file(&dest);
            }
            Err(TransportError::Cancelled) => return Err(KaraokeFailure::Cancelled),
            Err(error) => return Err(transport_failure(error)),
        }
    }
    Ok(())
}

fn cancel_remote(base: &str, token: Option<&str>, job_id: u64, transport: &dyn KaraokeTransport) {
    let fresh = AtomicBool::new(false);
    let _ = transport.request(
        "POST",
        &format!("{base}/jobs/{job_id}/cancel"),
        token,
        &fresh,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_graph_plays_one_track_or_blends_the_vocals_at_the_level() {
        assert_eq!(
            KaraokeAudioGraph::Single { track: 1 }.lavfi(),
            "[aid1]anull[ao]"
        );
        let blend = |level| {
            KaraokeAudioGraph::Blend {
                instrumental: 2,
                vocals: 3,
                level,
            }
            .lavfi()
        };
        assert_eq!(
            blend(50),
            "[aid3]volume=0.50[vocals];[aid2][vocals]amix=inputs=2:normalize=0:duration=first[ao]"
        );
        assert!(blend(5).contains("volume=0.05["));
        assert!(blend(100).contains("volume=1.00["));
        assert!(blend(250).contains("volume=1.00["), "clamped to 100");
    }
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Stub {
        upload: Mutex<Option<Result<KaraokeResponse, TransportError>>>,
        upload_limit: Option<u64>,
        uploads: Mutex<Vec<PathBuf>>,
        capture: Option<PathBuf>,
        requests: Mutex<VecDeque<Result<KaraokeResponse, TransportError>>>,
        downloads: Mutex<Vec<(String, u16, Vec<u8>)>>,
        log: Mutex<Vec<String>>,
        cancel_after_upload: Option<&'static AtomicBool>,
        /// Scripted live progress frames; `None` = no live channel (the default transport).
        live: Mutex<Option<VecDeque<LiveFrame>>>,
        /// Raised when the live script reaches [`CANCEL_MARKER`].
        live_cancel: Option<&'static AtomicBool>,
    }

    type LiveFrame = Result<Option<String>, TransportError>;

    /// A scripted live channel; `cancel` is raised when the script reaches a `Cancel` marker.
    struct ScriptedEvents {
        frames: VecDeque<LiveFrame>,
        cancel: Option<&'static AtomicBool>,
    }

    const CANCEL_MARKER: &str = "<cancel>";

    impl KaraokeEventStream for ScriptedEvents {
        fn next_text(&mut self, _wait: Duration) -> Result<Option<String>, TransportError> {
            match self.frames.pop_front() {
                Some(Ok(Some(text))) if text == CANCEL_MARKER => {
                    if let Some(flag) = self.cancel {
                        flag.store(true, Ordering::Release);
                    }
                    Ok(None)
                }
                Some(frame) => frame,
                None => Err(TransportError::Network("script ended".to_owned())),
            }
        }
    }

    impl KaraokeTransport for Stub {
        fn open_events(
            &self,
            url: &str,
            token: Option<&str>,
            _cancel: &AtomicBool,
        ) -> Result<Box<dyn KaraokeEventStream>, TransportError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("WS {url} token={}", token.unwrap_or("-")));
            match self.live.lock().unwrap().take() {
                Some(frames) => Ok(Box::new(ScriptedEvents {
                    frames,
                    cancel: self.live_cancel,
                })),
                None => Err(TransportError::Network(
                    "upgrade refused with HTTP 404".to_owned(),
                )),
            }
        }

        fn upload(
            &self,
            url: &str,
            token: Option<&str>,
            file: &Path,
            title: Option<&str>,
            progress: &dyn Fn(u64, u64),
            _cancel: &AtomicBool,
        ) -> Result<KaraokeResponse, TransportError> {
            self.log.lock().unwrap().push(format!(
                "UPLOAD {url} token={} title={}",
                token.unwrap_or("-"),
                title.unwrap_or("-")
            ));
            progress(50, 100);
            progress(100, 100);
            self.uploads.lock().unwrap().push(file.to_owned());
            if let Some(limit) = self.upload_limit
                && file.metadata().unwrap().len() > limit
            {
                return reply(413, "");
            }
            if let Some(capture) = &self.capture {
                fs::copy(file, capture).unwrap();
            }
            if let Some(flag) = self.cancel_after_upload {
                flag.store(true, Ordering::Release);
            }
            self.upload.lock().unwrap().take().expect("one upload")
        }

        fn request(
            &self,
            method: &str,
            url: &str,
            _token: Option<&str>,
            _cancel: &AtomicBool,
        ) -> Result<KaraokeResponse, TransportError> {
            self.log.lock().unwrap().push(format!("{method} {url}"));
            self.requests
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(KaraokeResponse {
                    status: 200,
                    body: b"{}".to_vec(),
                }))
        }

        fn download(
            &self,
            url: &str,
            _token: Option<&str>,
            dest: &Path,
            _cancel: &AtomicBool,
        ) -> Result<u16, TransportError> {
            self.log.lock().unwrap().push(format!("DOWNLOAD {url}"));
            let downloads = self.downloads.lock().unwrap();
            let Some((_, status, body)) = downloads
                .iter()
                .find(|(suffix, _, _)| url.ends_with(suffix))
            else {
                return Ok(404);
            };
            if *status == 200 {
                fs::write(dest, body).unwrap();
            }
            Ok(*status)
        }
    }

    fn job(status: &str, extra: &str) -> Result<KaraokeResponse, TransportError> {
        Ok(KaraokeResponse {
            status: 200,
            body: format!(
                r#"{{"id":7,"job_token":"tok_7","status":"{status}","progress":40,"stage_note":null,"error":{extra},"title":"x"}}"#
            )
            .into_bytes(),
        })
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, KaraokeCache, String) {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("song.mp3");
        fs::write(&media, b"ID3 fake audio").unwrap();
        let cache = KaraokeCache::new(&dir.path().join("cache"));
        let key = cache_key(&media).unwrap();
        (dir, media, cache, key)
    }

    fn config() -> KaraokeServiceConfig {
        KaraokeServiceConfig::new(Some(" http://127.0.0.1:9/ "), Some(" secret "))
    }

    mod compact_upload;
    mod silent_service;

    #[test]
    fn service_url_normalization() {
        assert_eq!(normalize_service_url("  "), Ok(None));
        assert_eq!(
            normalize_service_url("https://k.example/ "),
            Ok(Some("https://k.example".to_owned()))
        );
        assert!(normalize_service_url("ftp://k").is_err());
        assert!(normalize_service_url("http://").is_err());
        assert!(normalize_service_url("http://k/?a").is_err());
        let config = config();
        assert_eq!(config.base_url.as_deref(), Some("http://127.0.0.1:9"));
        assert_eq!(config.token.as_deref(), Some("secret"));
        assert!(!KaraokeServiceConfig::new(Some(""), None).is_configured());
    }

    #[test]
    fn clearing_the_cache_spares_what_is_in_use_and_removes_what_a_crash_left() {
        let (_dir, _media, cache, _key) = fixture();
        assert_eq!(cache.clear(&[]).unwrap(), 0, "there is no cache yet");
        for key in ["one", "two", "three"] {
            let staging = cache.stage(key).unwrap();
            fs::write(staging.join(INSTRUMENTAL_ARTIFACT), b"stem").unwrap();
            cache.commit(key, &staging, None).unwrap();
        }
        let running = cache.stage("four").unwrap();
        let crashed = cache.stage("five").unwrap();
        let long_ago = std::time::SystemTime::now() - 2 * JOB_DEADLINE;
        let mut folder = File::options();
        folder.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS, without which no folder opens.
            folder.access_mode(0x100).custom_flags(0x0200_0000);
        }
        let folder = folder.open(&crashed).unwrap();
        folder.set_modified(long_ago).unwrap();
        drop(folder);

        assert_eq!(cache.clear(&[cache.entry_dir("two")]).unwrap(), 2);

        assert!(cache.read("one").is_none() && cache.read("three").is_none());
        assert!(cache.read("two").is_some());
        assert!(running.exists() && !crashed.exists());
    }

    /// A virus scanner opens a file that was just written, and Windows then moves neither the
    /// file nor its folder.
    #[cfg(windows)]
    #[test]
    fn a_finished_song_that_a_scanner_reads_for_a_moment_is_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_dir, _media, cache, _key) = fixture();
        let staging = cache.stage("one").unwrap();
        fs::write(staging.join(INSTRUMENTAL_ARTIFACT), b"stem").unwrap();
        let scanner = File::options()
            .read(true)
            .share_mode(7)
            .open(staging.join(INSTRUMENTAL_ARTIFACT))
            .unwrap();
        let scan = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(scanner);
        });

        let kept = cache.commit("one", &staging, None);

        scan.join().unwrap();
        assert!(kept.is_ok(), "{kept:?}");
        assert!(cache.read("one").is_some());
    }

    #[test]
    fn cache_key_changes_when_the_file_changes() {
        let (_dir, media, _cache, key) = fixture();
        assert_eq!(key.len(), 32);
        assert_eq!(cache_key(&media).unwrap(), key);
        // An edited song may keep its length: then only its time tells.
        let file = File::options().write(true).open(&media).unwrap();
        let time = file.metadata().unwrap().modified().unwrap();
        file.set_modified(time + Duration::from_secs(1)).unwrap();
        assert_ne!(cache_key(&media).unwrap(), key);
        file.set_modified(time).unwrap();
        assert_eq!(cache_key(&media).unwrap(), key);
        fs::write(&media, b"a longer replacement audio body").unwrap();
        assert_ne!(cache_key(&media).unwrap(), key);
    }

    #[test]
    fn completed_job_downloads_stems_caches_them_and_second_run_is_offline() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(Ok(KaraokeResponse {
            status: 201,
            body: job("queued", "null").unwrap().body,
        }));
        stub.requests
            .lock()
            .unwrap()
            .extend([job("separating", "null"), job("completed", "null")]);
        stub.downloads.lock().unwrap().extend([
            (
                INSTRUMENTAL_ARTIFACT.to_owned(),
                200,
                b"INSTRUMENTAL".to_vec(),
            ),
            (
                LYRICS_ARTIFACT.to_owned(),
                200,
                b"[00:01.00]Hello\n[00:02.00]World\n".to_vec(),
            ),
            (VOCALS_ARTIFACT.to_owned(), 404, Vec::new()),
        ]);
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: Some("Song"),
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let seen = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let stems = run_job(&request, &stub, &cancel, &|_| {}, &|p| {
            seen.lock().unwrap().push(p)
        })
        .expect("stems");
        assert_eq!(fs::read(&stems.instrumental).unwrap(), b"INSTRUMENTAL");
        assert!(
            stems.vocals.is_none(),
            "a missing vocals stem stays optional"
        );
        let lyrics = stems.lyrics_document().expect("lyrics");
        assert!(lyrics.has_timings);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(stems.job_id, Some(7));
        let log = stub.log.lock().unwrap().clone();
        assert_eq!(
            log[0],
            "UPLOAD http://127.0.0.1:9/jobs/upload token=secret title=Song"
        );
        assert!(log.contains(&"GET http://127.0.0.1:9/jobs/7/status".to_owned()));
        assert!(log.contains(&"DOWNLOAD http://127.0.0.1:9/share/tok_7/karaoke.mp3".to_owned()));
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&KaraokeProgress::Uploading {
            sent: 50,
            total: 100
        }));
        assert!(seen.iter().any(|p| matches!(
            p,
            KaraokeProgress::Processing {
                status: KaraokeJobStatus::Separating,
                percent: Some(40),
                ..
            }
        )));
        assert!(seen.contains(&KaraokeProgress::Downloading { job_id: 7 }));
        // No staging directories are left behind.
        let leftovers: Vec<_> = fs::read_dir(cache.entry_dir(&key).parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty());

        // Second run: cache hit, no network even with networking forbidden.
        let offline = Stub::default();
        let private = KaraokeJobRequest {
            allow_network: false,
            ffmpeg: None,
            ..request
        };
        let again = run_job(&private, &offline, &cancel, &|_| {}, &|_| {}).expect("cached");
        assert_eq!(again, stems);
        assert!(offline.log.lock().unwrap().is_empty());
    }

    #[test]
    fn plain_lyrics_text_is_used_when_the_service_has_no_synced_sheet() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("completed", "null"));
        stub.downloads.lock().unwrap().extend([
            (
                INSTRUMENTAL_ARTIFACT.to_owned(),
                200,
                b"INSTRUMENTAL".to_vec(),
            ),
            (
                PLAIN_LYRICS_ARTIFACT.to_owned(),
                200,
                b"Should auld acquaintance\nbe forgot\n".to_vec(),
            ),
            (VOCALS_ARTIFACT.to_owned(), 200, b"VOCALS".to_vec()),
        ]);
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let stems = run_job(&request, &stub, &AtomicBool::new(false), &|_| {}, &|_| {}).unwrap();
        let lyrics = stems.lyrics_document().expect("plain lyrics");
        assert!(!lyrics.has_timings);
        assert_eq!(lyrics.lines.len(), 2);
        assert!(stems.vocals.is_some());
        let log = stub.log.lock().unwrap();
        assert!(log.contains(&"DOWNLOAD http://127.0.0.1:9/share/tok_7/lyrics.lrc".to_owned()));
        assert!(log.contains(&"DOWNLOAD http://127.0.0.1:9/share/tok_7/lyrics.txt".to_owned()));
    }

    #[test]
    fn failed_job_reports_the_service_error_and_caches_nothing() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        stub.requests
            .lock()
            .unwrap()
            .push_back(job("failed", "\"separation crashed\""));
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let error =
            run_job(&request, &stub, &AtomicBool::new(false), &|_| {}, &|_| {}).unwrap_err();
        assert_eq!(
            error,
            KaraokeFailure::JobFailed("separation crashed".to_owned())
        );
        assert_eq!(error.message(), "Karaoke job failed");
        assert!(cache.read(&key).is_none());
    }

    #[test]
    fn cancel_while_processing_cancels_the_remote_job() {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        let (_dir, media, cache, key) = fixture();
        let stub = Stub {
            cancel_after_upload: Some(&CANCEL),
            ..Stub::default()
        };
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let error = run_job(&request, &stub, &CANCEL, &|_| {}, &|_| {}).unwrap_err();
        assert_eq!(error, KaraokeFailure::Cancelled);
        assert!(
            stub.log
                .lock()
                .unwrap()
                .contains(&"POST http://127.0.0.1:9/jobs/7/cancel".to_owned())
        );
    }

    fn stage(status: &str, progress: i64, note: &str) -> LiveFrame {
        let note = if note.is_empty() {
            "null".to_owned()
        } else {
            format!("\"{note}\"")
        };
        Ok(Some(format!(
            r#"{{"type":"stage_change","job_id":7,"status":"{status}","progress":{progress},"stage_note":{note},"error":null,"ts":"2026-12-05T10:00:00+00:00"}}"#
        )))
    }

    fn heartbeat(status: &str, progress: i64) -> LiveFrame {
        Ok(Some(format!(
            r#"{{"type":"heartbeat","job_id":7,"status":"{status}","progress":{progress},"ts":"2026-12-05T10:00:05+00:00"}}"#
        )))
    }

    fn stems_downloads(stub: &Stub) {
        stub.downloads.lock().unwrap().extend([
            (
                "/share/tok_7/karaoke.mp3".to_owned(),
                200,
                b"instrumental".to_vec(),
            ),
            (
                "/share/tok_7/vocals.mp3".to_owned(),
                200,
                b"vocals".to_vec(),
            ),
        ]);
    }

    fn status_polls(stub: &Stub) -> usize {
        stub.log
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("GET ") && line.ends_with("/status"))
            .count()
    }

    #[test]
    fn live_progress_url_follows_the_service_scheme() {
        assert_eq!(
            live_progress_url("https://karaoke.example", 715).as_deref(),
            Some("wss://karaoke.example/ws/715")
        );
        assert_eq!(
            live_progress_url("http://127.0.0.1:9/base", 7).as_deref(),
            Some("ws://127.0.0.1:9/base/ws/7")
        );
        assert_eq!(live_progress_url("ftp://x", 7), None);
    }

    #[test]
    fn live_progress_drives_the_job_without_status_polls() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        *stub.live.lock().unwrap() = Some(VecDeque::from([
            // Replay of the current state on connect: nothing new.
            stage("queued", 0, ""),
            Ok(None),
            stage("separating", 40, "Separating stems"),
            heartbeat("separating", 40),
            Ok(Some(
                r#"{"type":"cost_update","job_id":7,"vast_cost":0.01,"vast_instance_id":null,"phase":"provisioned","ts":"x"}"#
                    .to_owned(),
            )),
            // Another job's frame on a shared feed is ignored.
            Ok(Some(
                r#"{"type":"stage_change","job_id":8,"status":"failed","progress":0,"error":"other"}"#
                    .to_owned(),
            )),
            stage("transcribing", 80, ""),
            stage("finalizing", 95, ""),
            stage("completed", 100, ""),
        ]));
        stems_downloads(&stub);
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let seen = Mutex::new(Vec::new());
        let stems = run_job(
            &request,
            &stub,
            &AtomicBool::new(false),
            &|_| {},
            &|event| {
                if let KaraokeProgress::Processing {
                    status, percent, ..
                } = event
                {
                    seen.lock().unwrap().push((status, percent));
                }
            },
        )
        .unwrap();
        assert!(stems.instrumental.is_file());
        assert_eq!(status_polls(&stub), 0, "{:?}", stub.log.lock().unwrap());
        assert!(
            stub.log
                .lock()
                .unwrap()
                .contains(&"WS ws://127.0.0.1:9/ws/7 token=secret".to_owned())
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                (KaraokeJobStatus::Queued, Some(40)),
                (KaraokeJobStatus::Queued, Some(0)),
                (KaraokeJobStatus::Separating, Some(40)),
                (KaraokeJobStatus::Transcribing, Some(80)),
                (KaraokeJobStatus::Finalizing, Some(95)),
                (KaraokeJobStatus::Completed, Some(100)),
            ]
        );
        assert_eq!(KaraokeJobStatus::Finalizing.label(), "Finishing up");
    }

    #[test]
    fn a_dropped_live_channel_falls_back_to_polling_and_completes() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        *stub.live.lock().unwrap() = Some(VecDeque::from([
            stage("separating", 40, ""),
            Err(TransportError::Network("connection reset".to_owned())),
        ]));
        stub.requests
            .lock()
            .unwrap()
            .extend([job("separating", "null"), job("completed", "null")]);
        stems_downloads(&stub);
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let sleeps = Mutex::new(0);
        run_job(
            &request,
            &stub,
            &AtomicBool::new(false),
            &|interval| {
                assert_eq!(interval, STATUS_POLL_INTERVAL);
                *sleeps.lock().unwrap() += 1;
            },
            &|_| {},
        )
        .unwrap();
        assert_eq!(status_polls(&stub), 2);
        assert_eq!(*sleeps.lock().unwrap(), 2);
        assert!(cache.read(&key).is_some());
    }

    #[test]
    fn a_protocol_mismatch_or_refused_upgrade_falls_back_to_polling() {
        for frames in [
            Some(VecDeque::from([Ok(Some("<html>proxy</html>".to_owned()))])),
            Some(VecDeque::from([Ok(Some(
                r#"{"type":"error","job_id":7,"error":"job not found","ts":"x"}"#.to_owned(),
            ))])),
            Some(VecDeque::from([Ok(Some(
                r#"{"type":"stage_change","job_id":7,"progress":5}"#.to_owned(),
            ))])),
            None,
        ] {
            let (_dir, media, cache, key) = fixture();
            let stub = Stub::default();
            *stub.upload.lock().unwrap() = Some(job("queued", "null"));
            *stub.live.lock().unwrap() = frames;
            stub.requests
                .lock()
                .unwrap()
                .push_back(job("completed", "null"));
            stems_downloads(&stub);
            let config = config();
            let request = KaraokeJobRequest {
                media: &media,
                title: None,
                config: &config,
                cache: &cache,
                cache_key: &key,
                allow_network: true,
                ffmpeg: None,
            };
            run_job(&request, &stub, &AtomicBool::new(false), &|_| {}, &|_| {}).unwrap();
            assert_eq!(status_polls(&stub), 1);
        }
    }

    #[test]
    fn a_failed_job_on_the_live_channel_reports_the_service_error() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        *stub.live.lock().unwrap() = Some(VecDeque::from([Ok(Some(
            r#"{"type":"stage_change","job_id":7,"status":"failed","progress":40,"stage_note":null,"error":"GPU worker crashed","ts":"x"}"#
                .to_owned(),
        ))]));
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let error =
            run_job(&request, &stub, &AtomicBool::new(false), &|_| {}, &|_| {}).unwrap_err();
        assert_eq!(
            error,
            KaraokeFailure::JobFailed("GPU worker crashed".to_owned())
        );
        assert_eq!(status_polls(&stub), 0);
    }

    #[test]
    fn cancel_while_following_live_progress_cancels_the_remote_job() {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        let (_dir, media, cache, key) = fixture();
        let stub = Stub {
            live_cancel: Some(&CANCEL),
            ..Stub::default()
        };
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        *stub.live.lock().unwrap() = Some(VecDeque::from([
            stage("separating", 40, ""),
            Ok(Some(CANCEL_MARKER.to_owned())),
            Ok(None),
        ]));
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let error = run_job(&request, &stub, &CANCEL, &|_| {}, &|_| {}).unwrap_err();
        assert_eq!(error, KaraokeFailure::Cancelled);
        assert!(
            stub.log
                .lock()
                .unwrap()
                .contains(&"POST http://127.0.0.1:9/jobs/7/cancel".to_owned())
        );
        assert_eq!(status_polls(&stub), 0, "{:?}", stub.log.lock().unwrap());
    }

    #[test]
    fn honest_failures_before_and_at_upload() {
        let (_dir, media, cache, key) = fixture();
        let unconfigured = KaraokeServiceConfig::default();
        let mut request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &unconfigured,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let none = Stub::default();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            run_job(&request, &none, &cancel, &|_| {}, &|_| {}),
            Err(KaraokeFailure::NotConfigured)
        );
        let config = config();
        request.config = &config;
        request.allow_network = false;
        assert_eq!(
            run_job(&request, &none, &cancel, &|_| {}, &|_| {}),
            Err(KaraokeFailure::Private),
            "private session never uploads"
        );
        assert!(none.log.lock().unwrap().is_empty());
        request.allow_network = true;

        for (status, expected) in [
            (401, KaraokeFailure::Unauthorized),
            (413, KaraokeFailure::TooLarge),
            (415, KaraokeFailure::Unsupported),
        ] {
            let stub = Stub::default();
            *stub.upload.lock().unwrap() = Some(Ok(KaraokeResponse {
                status,
                body: Vec::new(),
            }));
            assert_eq!(
                run_job(&request, &stub, &cancel, &|_| {}, &|_| {}),
                Err(expected)
            );
        }
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(Err(TransportError::Network("refused".to_owned())));
        assert_eq!(
            run_job(&request, &stub, &cancel, &|_| {}, &|_| {}),
            Err(KaraokeFailure::Unreachable("refused".to_owned()))
        );

        let wav = media.with_extension("opus");
        fs::write(&wav, b"x").unwrap();
        let opus_key = cache_key(&wav).unwrap();
        let opus = KaraokeJobRequest {
            media: &wav,
            cache_key: &opus_key,
            ..request
        };
        assert_eq!(
            run_job(&opus, &none, &cancel, &|_| {}, &|_| {}),
            Err(KaraokeFailure::Unsupported)
        );
    }

    #[test]
    fn status_polling_tolerates_brief_outages_then_reports_unreachable() {
        let (_dir, media, cache, key) = fixture();
        let stub = Stub::default();
        *stub.upload.lock().unwrap() = Some(job("queued", "null"));
        stub.requests.lock().unwrap().extend(
            (0..MAX_STATUS_FAILURES).map(|_| Err(TransportError::Network("reset".to_owned()))),
        );
        let config = config();
        let request = KaraokeJobRequest {
            media: &media,
            title: None,
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        assert!(matches!(
            run_job(&request, &stub, &AtomicBool::new(false), &|_| {}, &|_| {}),
            Err(KaraokeFailure::Unreachable(_))
        ));
        assert_eq!(
            stub.log.lock().unwrap().last().unwrap(),
            "POST http://127.0.0.1:9/jobs/7/cancel",
            "nobody will fetch the result"
        );
    }

    #[test]
    fn a_cancelled_upload_stops_instead_of_retrying() {
        use std::net::TcpListener;
        use std::thread;
        use std::time::Duration as StdDuration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(StdDuration::from_secs(5)))
                .unwrap();
            let mut sink = Vec::new();
            let _ = stream.read_to_end(&mut sink);
        });
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("song.mp3");
        fs::write(&media, vec![0u8; 256 * 1024]).unwrap();
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let result = UreqKaraokeTransport.upload(
            &format!("http://127.0.0.1:{port}/jobs/upload"),
            None,
            &media,
            None,
            &|_, _| {},
            &cancel,
        );
        assert_eq!(result, Err(TransportError::Cancelled));
        assert!(
            started.elapsed() < StdDuration::from_secs(4),
            "cancel returned promptly"
        );
        server.join().unwrap();
    }

    #[test]
    fn live_read_resumes_after_interruption_but_propagates_a_reset() {
        use tungstenite::Message;

        let mut reads = [
            Err(io::Error::from(ErrorKind::Interrupted).into()),
            Ok(Message::text("heartbeat")),
            Err(io::Error::from(ErrorKind::ConnectionReset).into()),
        ]
        .into_iter();
        let wait = Duration::from_millis(150);
        let elapsed = || Duration::from_millis(40);
        let mut receive = |_| reads.next().expect("unexpected extra read");
        assert_eq!(
            read_live_message(wait, elapsed, &mut receive).unwrap(),
            Message::text("heartbeat")
        );
        assert!(matches!(
            read_live_message(wait, elapsed, receive),
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::ConnectionReset
        ));
    }

    #[test]
    fn interrupted_live_reads_share_the_original_deadline() {
        let mut elapsed_ms = [40, 120, 150].into_iter();
        let mut waits = Vec::new();
        let result = read_live_message(
            Duration::from_millis(150),
            || Duration::from_millis(elapsed_ms.next().expect("read after deadline")),
            |remaining| {
                waits.push(remaining.as_millis());
                Err(io::Error::from(ErrorKind::Interrupted).into())
            },
        );
        assert_eq!(waits, [150, 110, 30]);
        assert!(matches!(
            result,
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::TimedOut
        ));
    }

    #[test]
    // tungstenite's handshake callback returns its HTTP error response by value.
    #[allow(clippy::result_large_err)]
    fn live_socket_sends_the_bearer_token_reads_frames_and_reports_the_close() {
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::thread;
        use tungstenite::handshake::server::{Request, Response};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket =
                tungstenite::accept_hdr(stream, |request: &Request, response: Response| {
                    let header = |name: &str| {
                        request
                            .headers()
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or("")
                            .to_owned()
                    };
                    seen_tx
                        .send((
                            request.uri().path().to_owned(),
                            header("authorization"),
                            header("user-agent"),
                            header("origin"),
                        ))
                        .unwrap();
                    Ok(response)
                })
                .unwrap();
            socket
                .send(tungstenite::Message::text(
                    r#"{"type":"heartbeat","job_id":7}"#,
                ))
                .unwrap();
            go_rx.recv().unwrap();
            socket.close(None).unwrap();
            // Drain until the client acknowledges the close.
            while socket.read().is_ok() {}
        });

        let cancel = AtomicBool::new(false);
        let mut events = UreqKaraokeTransport
            .open_events(
                &format!("ws://127.0.0.1:{port}/ws/7"),
                Some("secret"),
                &cancel,
            )
            .unwrap();
        assert_eq!(
            seen_rx.recv().unwrap(),
            (
                "/ws/7".to_owned(),
                "Bearer secret".to_owned(),
                KARAOKE_USER_AGENT.to_owned(),
                String::new()
            )
        );
        assert_eq!(
            events.next_text(Duration::from_secs(5)).unwrap().as_deref(),
            Some(r#"{"type":"heartbeat","job_id":7}"#)
        );
        let started = Instant::now();
        assert_eq!(events.next_text(Duration::from_millis(150)).unwrap(), None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "a quiet socket times out"
        );
        go_tx.send(()).unwrap();
        let mut closed = None;
        for _ in 0..40 {
            match events.next_text(Duration::from_millis(100)) {
                Ok(_) => {}
                Err(error) => {
                    closed = Some(error);
                    break;
                }
            }
        }
        assert!(
            matches!(closed, Some(TransportError::Network(_))),
            "{closed:?}"
        );
        drop(events);
        server.join().unwrap();

        // Nothing listening: the open fails, and the runner would poll.
        let refused = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = refused.local_addr().unwrap().port();
        drop(refused);
        assert!(
            UreqKaraokeTransport
                .open_events(&format!("ws://127.0.0.1:{dead}/ws/7"), None, &cancel)
                .is_err()
        );
    }

    /// Manual smoke against a real karaoke service: `OKP_KARAOKE_SMOKE_URL`,
    /// `OKP_KARAOKE_SMOKE_TOKEN_FILE` (optional) and `OKP_KARAOKE_SMOKE_MEDIA`, then
    /// `cargo test -p okp-core real_service_live_progress -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a real karaoke service"]
    fn real_service_live_progress_smoke() {
        use std::sync::atomic::AtomicUsize;

        struct Counting {
            polls: AtomicUsize,
        }
        impl KaraokeTransport for Counting {
            fn open_events(
                &self,
                url: &str,
                token: Option<&str>,
                cancel: &AtomicBool,
            ) -> Result<Box<dyn KaraokeEventStream>, TransportError> {
                UreqKaraokeTransport.open_events(url, token, cancel)
            }
            fn upload(
                &self,
                url: &str,
                token: Option<&str>,
                file: &Path,
                title: Option<&str>,
                progress: &dyn Fn(u64, u64),
                cancel: &AtomicBool,
            ) -> Result<KaraokeResponse, TransportError> {
                UreqKaraokeTransport.upload(url, token, file, title, progress, cancel)
            }
            fn request(
                &self,
                method: &str,
                url: &str,
                token: Option<&str>,
                cancel: &AtomicBool,
            ) -> Result<KaraokeResponse, TransportError> {
                if url.ends_with("/status") {
                    self.polls.fetch_add(1, Ordering::Relaxed);
                }
                UreqKaraokeTransport.request(method, url, token, cancel)
            }
            fn download(
                &self,
                url: &str,
                token: Option<&str>,
                dest: &Path,
                cancel: &AtomicBool,
            ) -> Result<u16, TransportError> {
                UreqKaraokeTransport.download(url, token, dest, cancel)
            }
        }

        let url = std::env::var("OKP_KARAOKE_SMOKE_URL").expect("OKP_KARAOKE_SMOKE_URL");
        let media = PathBuf::from(std::env::var("OKP_KARAOKE_SMOKE_MEDIA").expect("media"));
        let token = std::env::var("OKP_KARAOKE_SMOKE_TOKEN_FILE")
            .ok()
            .map(|file| fs::read_to_string(file).unwrap().trim().to_owned());
        let config = KaraokeServiceConfig::new(Some(&url), token.as_deref());
        let dir = tempfile::tempdir().unwrap();
        let cache = KaraokeCache::new(dir.path());
        let key = cache_key(&media).unwrap();
        let request = KaraokeJobRequest {
            media: &media,
            title: Some("OK Player live progress smoke"),
            config: &config,
            cache: &cache,
            cache_key: &key,
            allow_network: true,
            ffmpeg: None,
        };
        let transport = Counting {
            polls: AtomicUsize::new(0),
        };
        let started = Instant::now();
        let last = Mutex::new(None);
        let stems = run_job(
            &request,
            &transport,
            &AtomicBool::new(false),
            &|interval| std::thread::sleep(interval),
            &|event| {
                if let KaraokeProgress::Processing {
                    job_id,
                    status,
                    percent,
                    note,
                } = &event
                {
                    let line = format!("job {job_id}: {status:?} {percent:?} {note:?}");
                    let mut last = last.lock().unwrap();
                    if last.as_ref() != Some(&line) {
                        println!("{:>6.1} s  {line}", started.elapsed().as_secs_f64());
                        *last = Some(line);
                    }
                }
            },
        )
        .unwrap();
        println!(
            "completed in {:.1} s; status polls: {}; instrumental {} bytes; vocals {}; lyrics {}",
            started.elapsed().as_secs_f64(),
            transport.polls.load(Ordering::Relaxed),
            fs::metadata(&stems.instrumental).unwrap().len(),
            stems.vocals.is_some(),
            stems.lyrics.is_some()
        );
    }

    #[test]
    fn ureq_transport_sends_a_sized_multipart_upload_and_downloads() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    head.push(line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                seen.push((head, body));
                let reply: &[u8] = if seen.len() == 1 {
                    b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                } else {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nSTEMS"
                };
                let mut stream = stream;
                stream.write_all(reply).unwrap();
            }
            seen
        });

        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("Песня.flac");
        fs::write(&media, b"AUDIO-BYTES").unwrap();
        let reports = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let response = UreqKaraokeTransport
            .upload(
                &format!("http://127.0.0.1:{port}/jobs/upload"),
                Some("tkn"),
                &media,
                Some("Title"),
                &|sent, total| reports.lock().unwrap().push((sent, total)),
                &cancel,
            )
            .unwrap();
        assert_eq!(response.status, 201);
        let dest = dir.path().join("out.mp3");
        let status = UreqKaraokeTransport
            .download(
                &format!("http://127.0.0.1:{port}/share/t/karaoke.mp3"),
                None,
                &dest,
                &cancel,
            )
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(fs::read(&dest).unwrap(), b"STEMS");

        let seen = server.join().unwrap();
        let (head, body) = &seen[0];
        let head = head.join("").to_ascii_lowercase();
        assert!(head.starts_with("post /jobs/upload http/1.1"));
        assert!(head.contains("authorization: bearer tkn"));
        assert!(head.contains("content-type: multipart/form-data; boundary=okp-karaoke-"));
        assert!(
            !head.contains("transfer-encoding"),
            "the upload carries a Content-Length"
        );
        let body = String::from_utf8_lossy(body);
        assert!(body.contains("name=\"title\"\r\n\r\nTitle\r\n"));
        assert!(body.contains("filename=\"upload.flac\""));
        assert!(body.contains("\r\n\r\nAUDIO-BYTES\r\n--okp-karaoke-"));
        let reports = reports.lock().unwrap();
        let (last_sent, total) = *reports.last().unwrap();
        assert_eq!(last_sent, total);
        assert_eq!(total as usize, body.len());
    }

    fn checked(
        responses: Vec<Result<KaraokeResponse, TransportError>>,
        token: Option<&str>,
    ) -> KaraokeConnection {
        let stub = Stub {
            requests: Mutex::new(responses.into()),
            ..Stub::default()
        };
        let config = KaraokeServiceConfig::new(Some("http://svc.example/"), token);
        let result = check_service(&config, &stub, &AtomicBool::new(false));
        assert_eq!(
            *stub.log.lock().unwrap(),
            vec!["GET http://svc.example/me".to_owned()]
        );
        result
    }

    fn reply(status: u16, body: &str) -> Result<KaraokeResponse, TransportError> {
        Ok(KaraokeResponse {
            status,
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn a_service_that_is_not_running_is_explained_in_plain_words() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let config = KaraokeServiceConfig {
            base_url: Some(format!("http://127.0.0.1:{port}")),
            ..Default::default()
        };
        let connection = check_service(&config, &UreqKaraokeTransport, &AtomicBool::new(false));
        assert_eq!(connection.message(), "Karaoke service is unreachable");
        assert_eq!(
            connection.detail(false).as_deref(),
            Some("Nothing answers at this address")
        );
    }

    #[test]
    fn connection_test_reports_every_state_honestly() {
        let blank = Stub::default();
        assert_eq!(
            check_service(
                &KaraokeServiceConfig::new(Some("  "), Some("t")),
                &blank,
                &AtomicBool::new(false)
            ),
            KaraokeConnection::NotSetUp
        );
        assert!(
            blank.log.lock().unwrap().is_empty(),
            "blank URL never touches the network"
        );

        let ok = checked(
            vec![reply(
                200,
                r#"{"subject":"m","state":"machine_bearer","is_admin":true}"#,
            )],
            Some("tok"),
        );
        assert_eq!(
            ok,
            KaraokeConnection::Connected {
                auth: KaraokeAuthMode::MachineBearer
            }
        );
        assert_eq!(ok.message(), "Connected · Service token");
        let lan = checked(vec![reply(200, r#"{"state":"trusted_lan"}"#)], None);
        assert_eq!(lan.message(), "Connected · Trusted network");
        let future = checked(vec![reply(200, r#"{"state":"quantum_badge"}"#)], None);
        assert_eq!(
            future,
            KaraokeConnection::Connected {
                auth: KaraokeAuthMode::Other
            }
        );

        let refused = checked(
            vec![reply(401, r#"{"detail":"authentication required"}"#)],
            None,
        );
        assert_eq!(refused, KaraokeConnection::Unauthorized);
        assert_eq!(
            refused.detail(false).as_deref(),
            Some("This network is not trusted by the service: add a service token")
        );
        assert_eq!(
            KaraokeConnection::Unauthorized.detail(true).as_deref(),
            Some("The service did not accept this token")
        );
        assert_eq!(
            checked(vec![reply(403, "")], Some("x")),
            KaraokeConnection::Unauthorized
        );

        assert_eq!(
            checked(
                vec![Err(TransportError::Network(
                    "connection refused".to_owned()
                ))],
                None
            ),
            KaraokeConnection::Unreachable("connection refused".to_owned())
        );
        assert!(matches!(
            checked(vec![Err(TransportError::Timeout)], None),
            KaraokeConnection::Unreachable(_)
        ));
        assert_eq!(
            checked(vec![reply(404, r#"{"detail":"Not Found"}"#)], None),
            KaraokeConnection::Unexpected("HTTP 404: Not Found".to_owned())
        );
        assert_eq!(
            checked(vec![reply(200, "<html>router</html>")], None),
            KaraokeConnection::Unexpected(
                "The reply carries no karaoke service identity".to_owned()
            )
        );
    }

    #[test]
    fn token_hint_never_shows_the_whole_token() {
        assert_eq!(token_hint("short"), "••••");
        assert_eq!(
            token_hint("abcdefghijklmnopqrstuvwxyz0123456789"),
            "••••6789"
        );
        assert!(!token_hint("abcdefghijklmnop").contains("abcd"));
    }

    #[test]
    fn connection_test_over_a_real_socket_sends_the_bearer_token() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    head.push(line.trim_end().to_owned());
                }
                let authorized = head
                    .iter()
                    .any(|line| line.eq_ignore_ascii_case("authorization: bearer good-token"));
                let (status, body) = if authorized {
                    (
                        "200 OK",
                        r#"{"subject":"svc","state":"machine_bearer","is_admin":true}"#,
                    )
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"detail":"authentication required"}"#,
                    )
                };
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                seen.push(head[0].clone());
            }
            seen
        });
        let base = format!("http://127.0.0.1:{port}");
        let cancel = AtomicBool::new(false);
        let bad = check_service(
            &KaraokeServiceConfig::new(Some(&base), Some("wrong")),
            &UreqKaraokeTransport,
            &cancel,
        );
        let good = check_service(
            &KaraokeServiceConfig::new(Some(&base), Some("good-token")),
            &UreqKaraokeTransport,
            &cancel,
        );
        assert_eq!(bad, KaraokeConnection::Unauthorized);
        assert_eq!(
            good,
            KaraokeConnection::Connected {
                auth: KaraokeAuthMode::MachineBearer
            }
        );
        assert_eq!(
            server.join().unwrap(),
            vec!["GET /me HTTP/1.1".to_owned(); 2]
        );
    }
}
