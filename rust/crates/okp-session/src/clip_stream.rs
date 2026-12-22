//! The part of an online stream a clip needs, copied into a private local file.
//!
//! FFmpeg cuts on packets without re-encoding, so only the selection (from the
//! keyframe before it) is downloaded. YouTube slows down open-ended requests, so
//! its streams are read by the same bounded-range reader playback uses and served
//! to FFmpeg over loopback; other sites are read by FFmpeg itself.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use okp_core::media_download::is_public_http_url;
use okp_core::url_resolver::ResolvedUrlStream;
use okp_core::youtube_stream::{
    CancelHandle, StreamSpec, YoutubeStream, is_eligible_stream_url, is_test_loopback_stream_url,
    register_handoff,
};

/// Frames past B, so reordered frames at the cut are complete.
const TAIL_SECONDS: f64 = 1.0;
const READ_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: u64 = 16 * 1024;
/// Tests stand in for YouTube with a server on this machine.
const TEST_LOOPBACK: bool = cfg!(any(test, feature = "loopback-fixtures"));

fn needs_bounded_reads(url: &str) -> bool {
    is_eligible_stream_url(url) || (TEST_LOOPBACK && is_test_loopback_stream_url(url))
}

/// The addresses the player reads the current online video from. In memory only.
#[derive(Clone, PartialEq)]
pub struct ClipStream {
    media: Track,
    audio: Option<Track>,
    user_agent: Option<String>,
    referrer: Option<String>,
}

#[derive(Clone, PartialEq)]
struct Track {
    url: String,
    ext: Option<String>,
    length: Option<u64>,
}

// Signed addresses never reach a log.
impl std::fmt::Debug for ClipStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipStream")
            .field("separate_audio", &self.audio.is_some())
            .finish_non_exhaustive()
    }
}

impl ClipStream {
    /// The streams behind a resolved page. A live stream has no fixed range to cut.
    pub(crate) fn resolved(stream: &ResolvedUrlStream) -> Option<Self> {
        if stream.is_live || !is_public_http_url(&stream.media_url) {
            return None;
        }
        let audio = match stream.audio_url.as_deref() {
            Some(url) if !is_public_http_url(url) => return None,
            Some(url) => Some(Track {
                url: url.to_owned(),
                ext: stream.audio_ext.clone(),
                length: stream.audio_content_length,
            }),
            None => None,
        };
        Some(Self {
            media: Track {
                url: stream.media_url.clone(),
                ext: stream.media_ext.clone(),
                length: stream.media_content_length,
            },
            audio,
            user_agent: stream.user_agent.clone(),
            referrer: stream.referrer.clone(),
        })
    }

    /// A media address the player opens as it is.
    pub(crate) fn direct(url: &str) -> Option<Self> {
        is_public_http_url(url).then(|| Self {
            media: Track {
                url: url.to_owned(),
                ext: None,
                length: None,
            },
            audio: None,
            user_agent: None,
            referrer: None,
        })
    }

    pub(crate) const fn has_separate_audio(&self) -> bool {
        self.audio.is_some()
    }

    /// Open the inputs and build the FFmpeg arguments that copy `start..end` to
    /// `out` as Matroska, on the player's timeline. Keep the returned readers
    /// until FFmpeg exits.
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
            "error",
            "-y",
            "-copyts",
            "-start_at_zero",
        ]
        .map(str::to_owned)
        .into();
        let mut readers = Vec::new();
        for (track, is_audio) in std::iter::once((&self.media, false))
            .chain(self.audio.as_ref().map(|track| (track, true)))
        {
            // A remote playlist must not reach local files.
            args.extend(
                [
                    "-protocol_whitelist",
                    "http,https,tcp,tls,crypto,data,httpproxy",
                    "-rw_timeout",
                    "30000000",
                ]
                .map(str::to_owned),
            );
            let url = if needs_bounded_reads(&track.url) {
                let reader = LoopbackReader::start(StreamSpec {
                    url: track.url.clone(),
                    user_agent: self.user_agent.clone(),
                    referrer: self.referrer.clone(),
                    content_length: track.length,
                    is_audio,
                    private: true,
                    ext_hint: track.ext.clone(),
                    cache_scope: None,
                    resume_fraction: None,
                    allow_test_loopback: TEST_LOOPBACK,
                })?;
                let url = reader.url.clone();
                readers.push(reader);
                url
            } else {
                if let Some(agent) = &self.user_agent {
                    args.extend(["-user_agent".to_owned(), agent.clone()]);
                }
                if let Some(referrer) = &self.referrer {
                    args.extend(["-referer".to_owned(), referrer.clone()]);
                }
                track.url.clone()
            };
            args.extend([
                "-ss".to_owned(),
                format!("{start:.6}"),
                "-t".to_owned(),
                format!("{:.6}", end - start + TAIL_SECONDS),
                "-i".to_owned(),
                url,
            ]);
        }
        let audio = if self.has_separate_audio() {
            "1:a:0"
        } else {
            "0:a:0?"
        };
        args.extend(
            [
                "-map", "0:v:0?", "-map", audio, "-c", "copy", "-f", "matroska",
            ]
            .map(str::to_owned),
        );
        args.push(out.to_string_lossy().into_owned());
        Ok((args, readers))
    }
}

/// One YouTube track served to FFmpeg on loopback, under an unguessable path.
/// FFmpeg opens a second connection to seek before it drops the first one.
pub(crate) struct LoopbackReader {
    url: String,
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    cancel: CancelHandle,
}

impl LoopbackReader {
    fn start(spec: StreamSpec) -> io::Result<Self> {
        let uri = register_handoff(spec);
        // The registered path already holds a random UUID.
        let path = format!("/{}", uri.trim_start_matches("okpyt://"));
        let stream =
            YoutubeStream::open(&uri).ok_or_else(|| io::Error::other("the stream was refused"))?;
        let cancel = stream.cancel_handle();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let stopped = Arc::new(AtomicBool::new(false));
        let stream = Arc::new(Mutex::new(stream));
        let reader = Self {
            url: format!("http://{address}{path}"),
            address,
            stopped: Arc::clone(&stopped),
            cancel,
        };
        thread::Builder::new()
            .name("okp-clip-stream".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(connection) = connection else { continue };
                    let (stream, path) = (Arc::clone(&stream), path.clone());
                    let _ = thread::Builder::new()
                        .name("okp-clip-stream-read".into())
                        .spawn(move || serve(connection, &path, &stream));
                }
            })?;
        Ok(reader)
    }
}

impl Drop for LoopbackReader {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel.cancel();
        // Wake the accept loop so its thread ends.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

fn serve(mut connection: TcpStream, path: &str, stream: &Mutex<YoutubeStream>) -> io::Result<()> {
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

    let (mut offset, last) = range.unwrap_or((0, None));
    let mut buffer = vec![0; READ_BYTES];
    // The first bytes also tell the total size.
    let first = read_at(stream, offset, &mut buffer);
    let total = stream.lock().unwrap_or_else(PoisonError::into_inner).size();
    let (Some(total), true) = (total, first.is_ok()) else {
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
        end.saturating_sub(offset)
    )?;
    let mut count = first?;
    while count > 0 && offset < end {
        let send = count.min(usize::try_from(end - offset).unwrap_or(count));
        connection.write_all(&buffer[..send])?;
        offset += send as u64;
        if offset < end {
            count = read_at(stream, offset, &mut buffer)?;
        }
    }
    Ok(())
}

fn read_at(stream: &Mutex<YoutubeStream>, offset: u64, out: &mut [u8]) -> io::Result<usize> {
    let mut stream = stream.lock().unwrap_or_else(PoisonError::into_inner);
    if !stream.seek_to(offset) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    stream.read_into(out)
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
