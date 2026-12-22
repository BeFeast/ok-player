//! The part of an online video a clip needs, copied into a private local file.
//!
//! FFmpeg cuts on packets without re-encoding, so only the selection (from the
//! keyframe before it) is downloaded. It reads from [`LoopbackReader`], never from
//! the site: YouTube slows down open-ended requests, FFmpeg reports success after
//! a broken download, and its arguments are visible to other processes.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use okp_core::media_download::is_public_http_url;
use okp_core::url_resolver::ResolvedUrlStream;
use okp_core::youtube_stream::{is_manifest_url, is_youtube_variant_playlist};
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
const BLOCK_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: u64 = 16 * 1024;
/// How FFmpeg reports a playlist segment it could not read. It skips the segment
/// and still exits with 0.
const LOST_SEGMENT: [&str; 3] = [
    "Failed to open segment",
    "failed too many times",
    "Stream ends prematurely",
];
/// Tests stand in for YouTube with a server on this machine.
const TEST_LOOPBACK: bool = cfg!(any(test, feature = "loopback-fixtures"));

/// The addresses the player reads the current online video from. In memory only.
#[derive(Clone, PartialEq)]
pub struct ClipStream {
    media: String,
    audio: Option<String>,
    user_agent: Option<String>,
    referrer: Option<String>,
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
        })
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
            })
        })
    }

    pub(crate) const fn has_separate_audio(&self) -> bool {
        self.audio.is_some()
    }

    /// Open the inputs and build the FFmpeg arguments that copy `start..end` to
    /// `out` as Matroska, on the player's timeline. Keep the returned readers
    /// until FFmpeg exits, then ask [`is_complete`].
    pub(crate) fn stage_args(
        &self,
        start: f64,
        end: f64,
        out: &Path,
    ) -> io::Result<(Vec<String>, Vec<LoopbackReader>)> {
        let mut args: Vec<String> = [
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "warning",
            "-y",
            "-copyts",
            "-start_at_zero",
        ]
        .map(str::to_owned)
        .into();
        let mut readers = Vec::new();
        for url in std::iter::once(&self.media).chain(&self.audio) {
            let playlist = is_chosen_playlist(url);
            let source = if playlist {
                Source::Playlist(url.clone())
            } else {
                Source::File(RemoteFile::new(
                    url,
                    self.user_agent.clone(),
                    self.referrer.clone(),
                ))
            };
            let reader = LoopbackReader::start(source)?;
            // Neither a playlist nor a file posing as one may reach local files.
            let protocols = if playlist {
                "http,https,tcp,tls,crypto,data,httpproxy"
            } else {
                "http,tcp"
            };
            args.extend(
                ["-protocol_whitelist", protocols, "-rw_timeout", "90000000"].map(str::to_owned),
            );
            if playlist && let Some(agent) = &self.user_agent {
                args.extend(["-user_agent".to_owned(), agent.clone()]);
            }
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
            readers.push(reader);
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
        Ok((args, readers))
    }
}

/// FFmpeg ends a broken input early with a zero exit status. The readers know
/// what they failed to deliver; FFmpeg itself says which segments it skipped.
pub(crate) fn is_complete(warnings: &str, readers: &[LoopbackReader]) -> bool {
    readers
        .iter()
        .all(|reader| !reader.failed.load(Ordering::Acquire))
        && !LOST_SEGMENT.iter().any(|lost| warnings.contains(lost))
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
    user_agent: Option<String>,
    referrer: Option<String>,
    agent: ureq::Agent,
    /// The last block, with its offset. FFmpeg reads forward in small steps.
    block: Mutex<(u64, Vec<u8>, u64)>,
}

impl RemoteFile {
    fn new(url: &str, user_agent: Option<String>, referrer: Option<String>) -> Self {
        Self {
            url: url.to_owned(),
            user_agent,
            referrer,
            agent: ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(BLOCK_TIMEOUT))
                    .http_status_as_error(false)
                    .build(),
            ),
            block: Mutex::default(),
        }
    }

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
        let mut request = self
            .agent
            .get(&self.url)
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes={offset}-{last}"));
        if let Some(agent) = &self.user_agent {
            request = request.header("User-Agent", agent);
        }
        if let Some(referrer) = &self.referrer {
            request = request.header("Referer", referrer);
        }
        let mut response = request.call().map_err(io::Error::other)?;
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

enum Source {
    File(RemoteFile),
    /// FFmpeg reads the segments itself; only the address stays out of its arguments.
    Playlist(String),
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
    fn start(source: Source) -> io::Result<Self> {
        // FFmpeg accepts a playlist only under its usual extension.
        let name = match &source {
            Source::File(_) => "media",
            Source::Playlist(_) => "index.m3u8",
        };
        let path = format!("/{}/{name}", Uuid::new_v4());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let reader = Self {
            url: format!("http://{address}{path}"),
            address,
            stopped: Arc::default(),
            failed: Arc::default(),
        };
        let (stopped, failed) = (Arc::clone(&reader.stopped), Arc::clone(&reader.failed));
        let source = Arc::new(source);
        thread::Builder::new()
            .name("okp-clip-stream".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(connection) = connection else { continue };
                    let (source, path) = (Arc::clone(&source), path.clone());
                    let (stopped, failed) = (Arc::clone(&stopped), Arc::clone(&failed));
                    let _ = thread::Builder::new()
                        .name("okp-clip-stream-read".into())
                        .spawn(move || serve(connection, &path, &source, &stopped, &failed));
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
    source: &Source,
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
    let file = match source {
        Source::File(file) => file,
        Source::Playlist(url) => {
            return write!(
                connection,
                "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    };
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
