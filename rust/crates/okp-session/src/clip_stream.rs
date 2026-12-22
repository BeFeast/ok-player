//! The part of an online video a clip needs, copied into a private local file.
//!
//! FFmpeg cuts on packets without re-encoding, so only the selection (from the
//! keyframe before it) is downloaded. It reads from [`LoopbackReader`], never from
//! the site: YouTube slows down open-ended requests, FFmpeg reports success after
//! a broken download, and its arguments are visible to other processes. The parts
//! of a YouTube playlist are joined here for the same reason; FFmpeg 7.1 also loses
//! the picture when it seeks in one made of MP4 fragments.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use okp_core::media_download::is_public_http_url;
use okp_core::url_resolver::ResolvedUrlStream;
use okp_core::youtube_stream::{is_manifest_url, is_youtube_variant_playlist};
use tempfile::NamedTempFile;
use ureq::ResponseExt as _;
use uuid::Uuid;

pub(crate) const LIVE: &str = "A live stream cannot be exported as a clip.";
pub(crate) const PLAYLIST: &str =
    "This video is streamed in parts (HLS or DASH) and cannot be exported as a clip yet.";

/// Frames past B, so reordered frames at the cut are complete.
const TAIL_SECONDS: f64 = 1.0;
/// FFmpeg seeks a transport stream to the keyframe after A, not before it.
const TRANSPORT_LEAD_SECONDS: f64 = 10.0;
/// One request to the site. YouTube serves ranges up to 4 MiB at full speed.
const BLOCK_BYTES: u64 = 2 << 20;
const REQUEST_PATIENCE: Duration = Duration::from_secs(60);
const CANCEL_POLL: Duration = Duration::from_millis(50);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: u64 = 16 * 1024;
/// A playlist or one of its parts. YouTube's are a few seconds long.
const MAX_PART_BYTES: u64 = 256 << 20;
/// Parts taken before A, in case one does not start with a keyframe.
const PLAYLIST_LEAD_SECONDS: f64 = 10.0;
/// Tests stand in for YouTube with a server on this machine.
const TEST_LOOPBACK: bool = cfg!(any(test, feature = "loopback-fixtures"));

/// The addresses the player reads the current online video from. In memory only.
#[derive(Clone, PartialEq)]
pub struct ClipStream {
    media: String,
    audio: Option<String>,
    user_agent: Option<String>,
    referrer: Option<String>,
    /// How long one request may take.
    patience: Duration,
}

// Signed addresses never reach a log.
impl std::fmt::Debug for ClipStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipStream")
            .field("separate_audio", &self.audio.is_some())
            .finish_non_exhaustive()
    }
}

/// YouTube's playlist of the one quality the resolver chose. Any other playlist
/// may list several, and FFmpeg would not pick the one being watched.
fn is_chosen_playlist(url: &str) -> bool {
    is_youtube_variant_playlist(url)
        || (TEST_LOOPBACK && url.starts_with("http://127.0.0.1:") && url.contains("/hls_playlist"))
}

impl ClipStream {
    /// The streams behind a resolved page, or why they cannot be cut.
    pub(crate) fn resolved(stream: &ResolvedUrlStream) -> Result<Self, &'static str> {
        if stream.is_live {
            return Err(LIVE);
        }
        let mut addresses = std::iter::once(&stream.media_url).chain(&stream.audio_url);
        if addresses.any(|url| {
            !is_public_http_url(url) || (is_manifest_url(url) && !is_chosen_playlist(url))
        }) {
            return Err(PLAYLIST);
        }
        Ok(Self {
            media: stream.media_url.clone(),
            audio: stream.audio_url.clone(),
            user_agent: stream.user_agent.clone(),
            referrer: stream.referrer.clone(),
            patience: REQUEST_PATIENCE,
        })
    }

    /// Give up on a silent server sooner.
    #[cfg(test)]
    pub(crate) fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// A media address the player opened as it is, or why it cannot be cut.
    /// `None`: not an HTTP address at all.
    pub(crate) fn direct(url: &str) -> Option<Result<Self, &'static str>> {
        is_public_http_url(url).then(|| {
            if is_manifest_url(url) {
                return Err(PLAYLIST);
            }
            Ok(Self {
                media: url.to_owned(),
                audio: None,
                user_agent: None,
                referrer: None,
                patience: REQUEST_PATIENCE,
            })
        })
    }

    pub(crate) const fn has_separate_audio(&self) -> bool {
        self.audio.is_some()
    }

    /// Open the inputs and build the FFmpeg arguments that copy `start..end` to
    /// `out` as Matroska, on the player's timeline. Keep the returned inputs until
    /// FFmpeg exits, then ask [`Inputs::are_complete`].
    pub(crate) fn stage_args(
        &self,
        start: f64,
        end: f64,
        out: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<String>, Inputs)> {
        let mut args: Vec<String> = [
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-copyts",
            "-start_at_zero",
        ]
        .map(str::to_owned)
        .into();
        let mut inputs = Inputs::default();
        for url in std::iter::once(&self.media).chain(&self.audio) {
            let site = Site {
                user_agent: self.user_agent.clone(),
                referrer: self.referrer.clone(),
                agent: http_agent(self.patience),
            };
            if is_chosen_playlist(url) {
                let (demuxer, file) = join_playlist(site, url, start, end, cancelled)?;
                args.extend(
                    ["-protocol_whitelist", "file", "-f", demuxer, "-i"].map(str::to_owned),
                );
                args.push(file.path().to_string_lossy().into_owned());
                inputs.joined.push(file);
                continue;
            }
            let reader = LoopbackReader::start(RemoteFile {
                url: url.clone(),
                site,
                block: Mutex::default(),
            })?;
            // A file posing as a playlist may reach neither local files nor other sites.
            // No timeout here: FFmpeg would take a pause of the reader for the end of
            // the file and report success. The reader itself gives up on a silent site.
            args.extend(["-protocol_whitelist", "http,tcp"].map(str::to_owned));
            let from = if is_transport_file(url) {
                (start - TRANSPORT_LEAD_SECONDS).max(0.0)
            } else {
                start
            };
            args.extend([
                "-ss".to_owned(),
                format!("{from:.6}"),
                "-t".to_owned(),
                format!("{:.6}", end - from + TAIL_SECONDS),
                "-i".to_owned(),
                reader.url.clone(),
            ]);
            inputs.readers.push(reader);
        }
        // The first tracks, like a local file. A capital V leaves out cover art.
        let (video, audio) = if self.has_separate_audio() {
            ("0:V:0", "1:a:0")
        } else {
            ("0:V:0?", "0:a:0?")
        };
        args.extend(
            ["-map", video, "-map", audio, "-c", "copy", "-f", "matroska"].map(str::to_owned),
        );
        args.push(out.to_string_lossy().into_owned());
        Ok((args, inputs))
    }
}

/// What FFmpeg reads while it copies the selection.
#[derive(Default)]
pub(crate) struct Inputs {
    readers: Vec<LoopbackReader>,
    joined: Vec<NamedTempFile>,
}

impl Inputs {
    /// FFmpeg ends a broken input early with a zero exit status. The readers know
    /// what they failed to deliver. Joined parts were all there before it started.
    pub(crate) fn are_complete(&self) -> bool {
        self.readers
            .iter()
            .all(|reader| !reader.failed.load(Ordering::Acquire))
    }
}

/// How to ask a media host.
struct Site {
    user_agent: Option<String>,
    referrer: Option<String>,
    agent: ureq::Agent,
}

fn http_agent(patience: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(patience))
            .http_status_as_error(false)
            .build(),
    )
}

impl Site {
    fn get(
        &self,
        url: &str,
        range: Option<String>,
    ) -> io::Result<ureq::http::Response<ureq::Body>> {
        let mut request = self.agent.get(url).header("Accept-Encoding", "identity");
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        if let Some(agent) = &self.user_agent {
            request = request.header("User-Agent", agent);
        }
        if let Some(referrer) = &self.referrer {
            request = request.header("Referer", referrer);
        }
        request.call().map_err(io::Error::other)
    }

    /// A whole small file and the address it came from in the end, or an error if
    /// any of it is missing.
    fn download(&self, url: &str) -> io::Result<(Vec<u8>, String)> {
        let mut response = self.get(url, None)?;
        if response.status().as_u16() != 200 {
            return Err(io::ErrorKind::NotFound.into());
        }
        let header = |name| response.headers().get(name)?.to_str().ok();
        let length: Option<u64> =
            header("Content-Length").and_then(|value| value.trim().parse().ok());
        // Without either the end of the connection is the end of the file, and a
        // broken one looks whole.
        let chunked = header("Transfer-Encoding")
            .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
        if length.is_none() && !chunked {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let address = response.get_uri().to_string();
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_PART_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let read = bytes.len() as u64;
        if read == 0 || read > MAX_PART_BYTES || length.is_some_and(|length| length != read) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok((bytes, address))
    }

    /// [`Self::download`] with one retry: a dropped connection is common, a lost
    /// file is not. A cancelled caller does not wait for a silent server; the
    /// request then ends on its own.
    fn fetch(
        self: &Arc<Self>,
        url: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<(Vec<u8>, String)> {
        let mut attempts = 0;
        loop {
            let (sender, receiver) = mpsc::channel();
            let (site, address) = (Arc::clone(self), url.to_owned());
            thread::Builder::new()
                .name("okp-clip-part".into())
                .spawn(move || sender.send(site.download(&address)))?;
            let outcome = loop {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                match receiver.recv_timeout(CANCEL_POLL) {
                    Ok(outcome) => break outcome,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                }
            };
            attempts += 1;
            if outcome.is_ok() || attempts == 2 {
                return outcome;
            }
        }
    }
}

/// The parts of one finished playlist, with their start and end times.
struct Playlist {
    header: Option<String>,
    parts: Vec<(f64, f64, String)>,
}

impl Playlist {
    /// Only what YouTube sends: one quality, finished, unencrypted, in whole files
    /// on one timeline.
    fn parse(text: &str, url: &str) -> io::Result<Self> {
        let unsupported = || io::Error::from(io::ErrorKind::Unsupported);
        let mut lines = text.lines().map(str::trim);
        if lines.next() != Some("#EXTM3U") {
            return Err(unsupported());
        }
        let (mut header, mut parts) = (None, Vec::new());
        let (mut at, mut duration, mut finished) = (0.0, None, false);
        for line in lines {
            if let Some(value) = line.strip_prefix("#EXTINF:") {
                let seconds = value.split(',').next().unwrap_or(value).trim();
                duration = seconds
                    .parse::<f64>()
                    .ok()
                    .filter(|d| d.is_finite() && *d >= 0.0);
            } else if let Some(value) = line.strip_prefix("#EXT-X-MAP:") {
                let name = value
                    .split_once("URI=\"")
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map(|(name, _)| name)
                    .filter(|_| header.is_none() && !value.contains("BYTERANGE"))
                    .ok_or_else(unsupported)?;
                header = Some(join_url(url, name).ok_or_else(unsupported)?);
            } else if line == "#EXT-X-ENDLIST" {
                finished = true;
            } else if [
                "#EXT-X-STREAM-INF",
                "#EXT-X-BYTERANGE",
                "#EXT-X-DISCONTINUITY",
            ]
            .iter()
            .any(|tag| line == *tag || line.starts_with(&format!("{tag}:")))
                || (line.starts_with("#EXT-X-KEY:") && !line.contains("METHOD=NONE"))
            {
                return Err(unsupported());
            } else if !line.is_empty() && !line.starts_with('#') {
                let length = duration.take().ok_or_else(unsupported)?;
                let part = join_url(url, line).ok_or_else(unsupported)?;
                parts.push((at, at + length, part));
                at += length;
            }
        }
        if !finished || parts.is_empty() {
            return Err(unsupported());
        }
        Ok(Self { header, parts })
    }
}

/// Download the parts of the playlist at `url` that hold `start..end` into one
/// file. The first part goes in as well: the player counts time from its start.
fn join_playlist(
    site: Site,
    url: &str,
    start: f64,
    end: f64,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(&'static str, NamedTempFile)> {
    let site = Arc::new(site);
    let (text, address) = site.fetch(url, cancelled)?;
    let text = String::from_utf8(text).map_err(|_| io::ErrorKind::Unsupported)?;
    let playlist = Playlist::parse(&text, &address)?;
    let mut file = tempfile::Builder::new().prefix("clip-parts-").tempfile()?;
    if let Some(header) = &playlist.header {
        file.write_all(&site.fetch(header, cancelled)?.0)?;
    }
    for (index, (from, to, part)) in playlist.parts.iter().enumerate() {
        if index == 0 || (*to > start - PLAYLIST_LEAD_SECONDS && *from < end + TAIL_SECONDS) {
            file.write_all(&site.fetch(part, cancelled)?.0)?;
        }
    }
    file.flush()?;
    let demuxer = if playlist.header.is_some() {
        "mov"
    } else {
        "mpegts"
    };
    Ok((demuxer, file))
}

/// Resolve a name in the playlist at `base`.
fn join_url(base: &str, name: &str) -> Option<String> {
    let base = base.split(['?', '#']).next()?;
    let host_end = base.find("://")? + 3;
    let path = base[host_end..].find('/').map(|slash| host_end + slash)?;
    let joined = if name.starts_with("https://") || name.starts_with("http://") {
        name.to_owned()
    } else if name.starts_with("//") {
        format!("{}{name}", &base[..host_end - 2])
    } else if name.starts_with('/') {
        format!("{}{name}", &base[..path])
    } else {
        format!("{}{name}", &base[..=base.rfind('/')?])
    };
    is_public_http_url(&joined).then_some(joined)
}

fn is_transport_file(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.to_ascii_lowercase();
    [".ts", ".m2ts", ".mts"]
        .iter()
        .any(|extension| path.ends_with(extension))
}

/// A file on a media host, read in bounded ranges.
struct RemoteFile {
    url: String,
    site: Site,
    /// The last block, with its offset. FFmpeg reads forward in small steps.
    block: Mutex<(u64, Vec<u8>, u64)>,
}

impl RemoteFile {
    /// The bytes at `offset`, up to the end of their block, and the file size.
    fn read(&self, offset: u64) -> io::Result<(Vec<u8>, u64)> {
        let mut block = self.block.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, bytes, total) = &*block;
        if offset < *base || offset >= base + bytes.len() as u64 {
            if *total > 0 && offset >= *total {
                return Ok((Vec::new(), *total));
            }
            // One retry: a dropped connection is common, a lost file is not.
            let (bytes, total) = self.fetch(offset).or_else(|_| self.fetch(offset))?;
            *block = (offset, bytes, total);
        }
        let (base, bytes, total) = &*block;
        let skip = usize::try_from(offset - base).unwrap_or(usize::MAX);
        Ok((bytes.get(skip..).unwrap_or_default().to_vec(), *total))
    }

    fn fetch(&self, offset: u64) -> io::Result<(Vec<u8>, u64)> {
        let last = offset + BLOCK_BYTES - 1;
        let mut response = self
            .site
            .get(&self.url, Some(format!("bytes={offset}-{last}")))?;
        let range = response
            .headers()
            .get("Content-Range")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if response.status().as_u16() == 416 {
            let total = range
                .as_deref()
                .and_then(|range| range.trim().strip_prefix("bytes */")?.parse().ok())
                .filter(|total| offset >= *total)
                .ok_or(io::ErrorKind::InvalidData)?;
            return Ok((Vec::new(), total));
        }
        // A server that ignores ranges cannot be read in parts.
        let (first, end, total) = range
            .as_deref()
            .filter(|_| response.status().as_u16() == 206)
            .and_then(parse_content_range)
            .ok_or(io::ErrorKind::Unsupported)?;
        if first != offset || end < first || end > last || end >= total {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let length = end - first + 1;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(length)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // A playlist without its usual name. Its segments are other files.
        if offset == 0 && bytes.starts_with(b"#EXTM3U") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok((bytes, total))
    }
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((
        first.trim().parse().ok()?,
        last.trim().parse().ok()?,
        total.trim().parse().ok()?,
    ))
}

/// One track served to FFmpeg on loopback, under an unguessable path. FFmpeg
/// opens a second connection to seek before it drops the first one.
pub(crate) struct LoopbackReader {
    url: String,
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    /// A part of the track could not be read. FFmpeg only sees a short file.
    failed: Arc<AtomicBool>,
}

impl LoopbackReader {
    fn start(file: RemoteFile) -> io::Result<Self> {
        let path = format!("/{}", Uuid::new_v4());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let reader = Self {
            url: format!("http://{address}{path}"),
            address,
            stopped: Arc::default(),
            failed: Arc::default(),
        };
        let (stopped, failed) = (Arc::clone(&reader.stopped), Arc::clone(&reader.failed));
        let file = Arc::new(file);
        thread::Builder::new()
            .name("okp-clip-stream".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(connection) = connection else { continue };
                    let (file, path) = (Arc::clone(&file), path.clone());
                    let (stopped, failed) = (Arc::clone(&stopped), Arc::clone(&failed));
                    let _ = thread::Builder::new()
                        .name("okp-clip-stream-read".into())
                        .spawn(move || serve(connection, &path, &file, &stopped, &failed));
                }
            })?;
        Ok(reader)
    }
}

impl Drop for LoopbackReader {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        // Wake the accept loop so its thread ends.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

fn serve(
    mut connection: TcpStream,
    path: &str,
    file: &RemoteFile,
    stopped: &AtomicBool,
    failed: &AtomicBool,
) -> io::Result<()> {
    connection.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    let mut lines = BufReader::new(connection.try_clone()?.take(MAX_REQUEST_BYTES)).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    let mut range = None;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("range")
        {
            range = parse_range(value);
        }
    }
    if request.split(' ').take(2).ne(["GET", path]) {
        return connection.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
    }
    let read = |offset| {
        file.read(offset)
            .inspect_err(|_| failed.store(true, Ordering::Release))
    };

    let (mut offset, last) = range.unwrap_or((0, None));
    // The first bytes also tell the total size.
    let Ok((mut bytes, total)) = read(offset) else {
        return connection.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n");
    };
    if offset >= total {
        return write!(
            connection,
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nConnection: close\r\n\r\n"
        );
    }
    let end = last.map_or(total, |last| total.min(last.saturating_add(1)));
    let status = if range.is_some() {
        format!(
            "206 Partial Content\r\nContent-Range: bytes {offset}-{}/{total}",
            end - 1
        )
    } else {
        "200 OK".to_owned()
    };
    write!(
        connection,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
        end - offset
    )?;
    loop {
        bytes.truncate(usize::try_from(end - offset).unwrap_or(usize::MAX));
        connection.write_all(&bytes)?;
        offset += bytes.len() as u64;
        if offset >= end || stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        bytes = read(offset)?.0;
        if bytes.is_empty() {
            failed.store(true, Ordering::Release);
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}

fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (first, last) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    let first = first.parse().ok()?;
    let last = match last.trim() {
        "" => None,
        last => Some(last.parse().ok().filter(|last| *last >= first)?),
    };
    Some((first, last))
}
