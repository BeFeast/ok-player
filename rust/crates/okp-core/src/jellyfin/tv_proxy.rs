//! A per-playback loopback origin for AVPlayer. Only the master supplied by
//! PlaybackInfo and resources referenced by its playlists have local routes.
//! The authenticated transport, query strings and upstream errors stay here.
use super::{
    Failure,
    tv_parts::{self, Cuts, Parts},
    tv_subtitles::{Asked, Report, Subtitles},
};
use crate::sha256sums::sha256_hex;
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use ureq::http::{Response, Uri};
use uuid::Uuid;

const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
const MAX_ROUTES: usize = 32768;
const MAX_SUBTITLES: u64 = 16 * 1024 * 1024;
type Get = dyn Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure> + Send + Sync;

/// Milliseconds the server took to answer, first request of each kind.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(super) struct Times {
    master: Option<u64>,
    playlist: Option<u64>,
    init: Option<u64>,
    segment: Option<u64>,
}

/// Where a film opens, and what its list of parts is made of.
pub(super) struct Opening {
    /// Seconds from the start of the film.
    pub(super) start: f64,
    pub(super) cuts: Cuts,
}

pub(super) struct Proxy {
    times: Arc<Mutex<Times>>,
    subtitles: Arc<Subtitles>,
    url: String,
    done: Arc<AtomicBool>,
    listener: thread::Thread,
}

impl Proxy {
    pub(super) fn start(
        origin: &str,
        item: Uuid,
        master: &str,
        Opening { start, cuts }: Opening,
        subtitles: Subtitles,
        get: impl Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure>
        + Send
        + Sync
        + 'static,
        stop: impl FnOnce() + Send + 'static,
    ) -> Result<Self, Failure> {
        let socket =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| Failure::Unavailable)?;
        socket
            .set_nonblocking(true)
            .map_err(|_| Failure::Unavailable)?;
        let local = socket.local_addr().map_err(|_| Failure::Unavailable)?;
        let subtitles = Arc::new(subtitles);
        let mut routes = Routes {
            origin: origin.parse().map_err(|_| Failure::InvalidServer)?,
            item,
            subtitles: Arc::clone(&subtitles),
            prefix: Uuid::new_v4(),
            bytes: 0,
            paths: HashMap::new(),
        };
        let path = routes.register(master, true)?;
        let url = format!("http://{local}{path}");
        let done = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Session {
            routes: Mutex::new(routes),
            done: done.clone(),
            get: Arc::new(get),
            start: if start.is_finite() {
                start.max(0.0)
            } else {
                0.0
            },
            cuts,
            listed: OnceLock::new(),
            first: Mutex::default(),
            times: Arc::default(),
            subtitles: Arc::clone(&subtitles),
        });
        let times = Arc::clone(&session.times);
        let worker = thread::Builder::new()
            .name("tv-hls".into())
            .spawn(move || {
                while !session.done.load(Ordering::Acquire) {
                    match socket.accept() {
                        Ok((stream, _)) => {
                            // Only the listener and active requests own this Arc.
                            if Arc::strong_count(&session) <= 8 {
                                let request = session.clone();
                                let _ = thread::Builder::new().name("tv-hls-get".into()).spawn(
                                    move || {
                                        let _ = request.serve(stream);
                                    },
                                );
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::park_timeout(Duration::from_millis(15));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                drop(socket);
                stop();
            })
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            times,
            subtitles,
            url,
            done,
            listener: worker.thread().clone(),
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn times(&self) -> Times {
        *self.times.lock().unwrap()
    }

    pub(super) fn subtitles(&self) -> Report {
        self.subtitles.report()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.listener.unpark();
    }
}

struct Routes {
    subtitles: Arc<Subtitles>,
    origin: Uri,
    item: Uuid,
    prefix: Uuid,
    bytes: usize,
    paths: HashMap<String, String>,
}

impl Routes {
    // Both Jellyfin playlists live directly under /Videos/{id}/. Resolve only
    // their known children, never a URL chosen by the loopback client.
    fn register(&mut self, raw: &str, master: bool) -> Result<String, Failure> {
        if raw.len() > 16384 || raw.contains(['#', '\\']) || raw.starts_with("//") {
            return Err(Failure::InvalidReply);
        }
        let full = raw.split('?').next().unwrap_or_default().contains("://");
        let uri: Uri = if full || raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("/Videos/{}/{raw}", self.item)
        }
        .parse()
        .map_err(|_| Failure::InvalidReply)?;
        let base = self.origin.path().trim_end_matches('/');
        let path = if full {
            if uri.scheme() != self.origin.scheme() || uri.authority() != self.origin.authority() {
                return Err(Failure::InvalidReply);
            }
            uri.path().strip_prefix(base).ok_or(Failure::InvalidReply)?
        } else {
            uri.path().strip_prefix(base).unwrap_or(uri.path())
        };
        let mut parts = path.splitn(4, '/');
        if parts.next() != Some("")
            || !parts
                .next()
                .is_some_and(|p| p.eq_ignore_ascii_case("Videos"))
            || !parts.next().is_some_and(|id| {
                matches!(id.len(), 32 | 36) && Uuid::parse_str(id).ok() == Some(self.item)
            })
        {
            return Err(Failure::InvalidReply);
        }
        let tail = parts.next().ok_or(Failure::InvalidReply)?;
        let ext = match tail {
            "master.m3u8" if master => "m3u8",
            "main.m3u8" if !master => "m3u8",
            _ if !master => {
                let (number, ext) = tail
                    .strip_prefix("hls1/main/")
                    .and_then(|s| s.split_once('.'))
                    .ok_or(Failure::InvalidReply)?;
                if !(number == "-1" || number.parse::<u32>().is_ok())
                    || !matches!(ext, "ts" | "mp4" | "m4s")
                {
                    return Err(Failure::InvalidReply);
                }
                ext
            }
            _ => return Err(Failure::InvalidReply),
        };
        let mut route = path.to_owned();
        for param in uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|s| !s.is_empty())
        {
            let key = param.split('=').next().unwrap_or_default();
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            {
                return Err(Failure::InvalidReply);
            }
            if key.eq_ignore_ascii_case("api_key") || key.eq_ignore_ascii_case("apikey") {
                continue;
            }
            route.push(if route.len() == path.len() { '?' } else { '&' });
            route.push_str(param);
        }
        // AVPlayer may request the same playlist repeatedly, including HEAD
        // before GET. Preserve segment identities across these refreshes.
        let key = if master {
            format!("/{}/master.m3u8", self.prefix.simple())
        } else {
            let hash = sha256_hex(route.as_bytes());
            format!("/{}/{hash}.{ext}", self.prefix.simple())
        };
        if !self.paths.contains_key(&key) {
            if self.paths.len() >= MAX_ROUTES
                || self.bytes + route.len() > 2 * MAX_MANIFEST as usize
            {
                return Err(Failure::InvalidReply);
            }
            self.bytes += route.len();
            self.paths.insert(key.clone(), route);
        }
        Ok(key)
    }

    /// The local name and server path of the segment AVPlayer reads first to open at
    /// `start`, unless that is the first one of the video. It goes back by one target
    /// duration, seen with tvOS 27.
    fn first_read(&self, playlist: &str, start: f64) -> Option<(String, String)> {
        let target = playlist
            .lines()
            .find_map(|line| line.strip_prefix("#EXT-X-TARGETDURATION:"))?;
        let start = start - target.parse::<f64>().ok()?;
        let (mut end, mut index) = (0.0, 0);
        for line in playlist.lines() {
            if let Some(length) = line.strip_prefix("#EXTINF:") {
                end += length.split(',').next()?.parse::<f64>().ok()?;
            } else if !line.starts_with('#') {
                if end > start {
                    let path = self.paths.get(line).filter(|_| index > 0)?;
                    return Some((line.to_owned(), path.clone()));
                }
                index += 1;
            }
        }
        None
    }

    fn directory(&self) -> String {
        format!("/{}", self.prefix.simple())
    }

    fn rewrite(&mut self, input: &str, master: bool) -> Result<String, Failure> {
        // Jellyfin breaks lines with CRLF on some systems.
        let mut lines = input
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .peekable();
        if lines.next() != Some("#EXTM3U") {
            return Err(Failure::InvalidReply);
        }
        // AVPlayer offers a "CC" track that is not there unless the list denies closed captions.
        // The denial has to stand on every stream or on none.
        let denies_captions = !input.contains("CLOSED-CAPTIONS");
        let mut result = String::from("#EXTM3U\n");
        while let Some(line) = lines.next() {
            if !line.starts_with('#') {
                result.push_str(&self.register(line, false)?);
            } else if line.starts_with("#EXT-X-STREAM-INF:")
                && lines.peek().is_some_and(|url| {
                    url.to_ascii_lowercase()
                        .contains("allowvideostreamcopy=false")
                })
            {
                // Next to a copied HDR film the server lists an encoded SDR one of the
                // same bandwidth. A screen without HDR asks for that one from the start.
                lines.next();
                continue;
            } else if line.starts_with("#EXT-X-STREAM-INF:") {
                // The base layer is played, so the Dolby Vision label has nothing to match.
                // The server's own subtitles are left out below: ours take their place.
                let line = without(line, "SUPPLEMENTAL-CODECS")?;
                let line = without(&line, "SUBTITLES")?;
                if line.contains("URI=") {
                    return Err(Failure::InvalidReply);
                }
                result.push_str(&line);
                if master && !self.subtitles.is_empty() {
                    result.push_str(",SUBTITLES=\"subs\"");
                }
                if denies_captions {
                    result.push_str(",CLOSED-CAPTIONS=NONE");
                }
            } else if !line.starts_with("#EXT")
                || line.starts_with("#EXT-X-IMAGE-STREAM-INF:")
                || line
                    .strip_prefix("#EXT-X-MEDIA:")
                    .is_some_and(|media| media.split(',').any(|part| part == "TYPE=SUBTITLES"))
            {
                // Jellyfin advertises optional Trickplay thumbnails, and text
                // subtitles when a request names a track. They have their own
                // authenticated playlists outside the video routes. Omit them
                // without granting access to them.
                continue;
            } else if let Some((before, attr)) = line.split_once("URI=\"") {
                let (uri, after) = attr.split_once('"').ok_or(Failure::InvalidReply)?;
                if !matches!(before.chars().last(), Some(':' | ',')) || after.contains("URI=") {
                    return Err(Failure::InvalidReply);
                }
                result.push_str(before);
                result.push_str("URI=\"");
                result.push_str(&self.register(uri, false)?);
                result.push('"');
                result.push_str(after);
            } else if line.contains("URI=") || line.contains("://") {
                return Err(Failure::InvalidReply);
            } else {
                result.push_str(line);
            }
            result.push('\n');
        }
        let lower = result.to_ascii_lowercase();
        if lower.contains("api_key") || lower.contains("apikey") || lower.contains("://") {
            return Err(Failure::InvalidReply);
        }
        // Only now: a title may name the site that a track comes from. It is text for the menu.
        if master {
            result.insert_str("#EXTM3U\n".len(), &self.subtitles.media(&self.directory()));
        }
        Ok(result)
    }
}

/// The tag without one quoted attribute.
fn without(line: &str, name: &str) -> Result<String, Failure> {
    let label = format!("{name}=\"");
    let Some((before, rest)) = line
        .split_once(&format!(",{label}"))
        .or_else(|| line.split_once(&format!(":{label}")))
    else {
        return Ok(line.to_owned());
    };
    let (_, after) = rest.split_once('"').ok_or(Failure::InvalidReply)?;
    // The first attribute of the tag leaves its colon behind and takes its comma along.
    Ok(if line[before.len()..].starts_with(':') {
        format!("{before}:{}", after.strip_prefix(',').unwrap_or(after))
    } else {
        format!("{before}{after}")
    })
}

/// The segment playback starts in, asked for ahead of AVPlayer.
#[derive(Default)]
enum First {
    #[default]
    Unknown,
    /// Its local name and its path on the server.
    Listed(String, String),
    /// The server answered. The body still streams.
    Waiting(String, Response<ureq::Body>),
    Spent,
}

struct Session {
    /// Seconds from the start of the video.
    start: f64,
    cuts: Cuts,
    /// The parts of the server's list, once it has come.
    listed: OnceLock<Parts>,
    first: Mutex<First>,
    times: Arc<Mutex<Times>>,
    subtitles: Arc<Subtitles>,
    routes: Mutex<Routes>,
    done: Arc<AtomicBool>,
    get: Arc<Get>,
}

/// The text of a list. None if it is larger than any list is.
fn manifest(response: Response<ureq::Body>) -> io::Result<Option<String>> {
    let mut body = String::new();
    let mut reader = response.into_body().into_reader().take(MAX_MANIFEST + 1);
    reader.read_to_string(&mut body)?;
    Ok((body.len() as u64 <= MAX_MANIFEST).then_some(body))
}

fn reject(stream: &mut TcpStream, code: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn valid_range(range: &str) -> bool {
    let Some((from, to)) = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')) else {
        return false;
    };
    if from.is_empty() {
        return to.parse::<u64>().is_ok_and(|n| n > 0);
    }
    from.parse::<u64>()
        .is_ok_and(|start| to.is_empty() || to.parse::<u64>().is_ok_and(|n| n >= start))
}

impl Session {
    fn parts(&self) -> Option<&Parts> {
        match &self.cuts {
            Cuts::Here(parts) => Some(parts),
            Cuts::Listed => self.listed.get(),
            Cuts::Unknown => None,
        }
    }

    fn read(&self, path: &str, range: Option<&str>) -> Result<Response<ureq::Body>, Failure> {
        if let Some(earlier) = self.parts().and_then(|parts| parts.before(path))
            && let Ok(response) = (self.get)(&earlier, None)
        {
            // ffmpeg is past it when all of it is here.
            let _ = io::copy(&mut response.into_body().into_reader(), &mut io::sink());
            // The server was told to stop meanwhile, and another request would begin anew.
            if self.done.load(Ordering::Acquire) {
                return Err(Failure::Expired);
            }
        }
        (self.get)(path, range)
    }

    fn fetch(
        &self,
        name: &str,
        path: &str,
        range: Option<&str>,
    ) -> Result<Response<ureq::Body>, Failure> {
        let asked = Instant::now();
        let init = path.contains("/hls1/main/-1.");
        if init {
            // The header alone makes Jellyfin encode or copy from 0:00 and begin again for
            // the segment that is wanted. Asked for that one first, it writes both.
            let mut first = self.first.lock().unwrap();
            if let First::Listed(..) = &*first
                && let First::Listed(name, path) = std::mem::replace(&mut *first, First::Spent)
                && let Ok(response) = self.read(&path, None)
            {
                self.times.lock().unwrap().segment = Some(millis(asked));
                *first = First::Waiting(name, response);
            }
        } else if range.is_none() {
            let mut first = self.first.lock().unwrap();
            if matches!(&*first, First::Waiting(waiting, _) if waiting == name)
                && let First::Waiting(_, response) = std::mem::replace(&mut *first, First::Spent)
            {
                return Ok(response);
            }
        }
        let asked = Instant::now();
        let response = self.read(path, range);
        let mut times = self.times.lock().unwrap();
        let time = if name.ends_with("/master.m3u8") {
            &mut times.master
        } else if name.ends_with(".m3u8") {
            &mut times.playlist
        } else if init {
            &mut times.init
        } else {
            &mut times.segment
        };
        time.get_or_insert(millis(asked));
        response
    }

    /// The viewer's track. Its text is read once, beside the requests for the picture: the
    /// server may need minutes to take it out of a large film for the first time.
    fn serve_text(
        self: &Arc<Self>,
        mut stream: TcpStream,
        head: bool,
        asked: Asked,
    ) -> io::Result<()> {
        let (item, directory) = {
            let routes = self.routes.lock().unwrap();
            (routes.item, routes.directory())
        };
        let (track, part) = match asked {
            Asked::Playlist(track) => (track, None),
            Asked::Part(track, part) => (track, Some(part)),
        };
        if !head && let Some(path) = self.subtitles.wanted(item, track) {
            // The text may outlast the film. It holds neither the listener nor a request.
            let (session, subtitles) = (Arc::downgrade(self), Arc::clone(&self.subtitles));
            let reading = Arc::clone(&self.get);
            let spawned = thread::Builder::new()
                .name("tv-hls-text".into())
                .spawn(move || {
                    let text = reading(&path, None).and_then(|response| {
                        if response.status() != 200 {
                            return Err(Failure::Unavailable);
                        }
                        let mut text = Vec::new();
                        let mut body = response.into_body().into_reader().take(MAX_SUBTITLES + 1);
                        body.read_to_end(&mut text)
                            .map_err(|_| Failure::Unavailable)?;
                        if text.len() as u64 > MAX_SUBTITLES || session.strong_count() == 0 {
                            return Err(Failure::InvalidReply);
                        }
                        Ok(text)
                    });
                    subtitles.arrived(track, text);
                });
            if spawned.is_err() {
                self.subtitles.arrived(track, Err(Failure::Unavailable));
            }
        }
        let (mime, data) = match part {
            None => (
                "application/vnd.apple.mpegurl",
                self.subtitles.playlist(&directory, track),
            ),
            Some(_) if head => ("text/vtt", String::new()),
            Some(part) => ("text/vtt", self.subtitles.part(track, part)),
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            data.len()
        )?;
        if !head {
            stream.write_all(data.as_bytes())?;
        }
        Ok(())
    }

    fn serve(self: &Arc<Self>, mut stream: TcpStream) -> io::Result<()> {
        // Darwin can inherit O_NONBLOCK from the listening socket. The worker
        // reads the HTTP request with a timeout even when accept precedes GET.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(&stream).take(16384);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut words = line.split_ascii_whitespace();
        let head = match words.next() {
            Some("GET") => false,
            Some("HEAD") => true,
            _ => return reject(&mut stream, "405 Method Not Allowed"),
        };
        let name = words.next().unwrap_or_default();
        let text = {
            let routes = self.routes.lock().unwrap();
            name.strip_prefix(&format!("{}/", routes.directory()))
                .and_then(|name| self.subtitles.asked(name))
        };
        if let Some(asked) = text {
            // Read what else the player says, or closing the connection resets it.
            let mut header = String::new();
            while reader.read_line(&mut header)? > 2 {
                header.clear();
            }
            return self.serve_text(stream, head, asked);
        }
        let Some(path) = self.routes.lock().unwrap().paths.get(name).cloned() else {
            return reject(&mut stream, "404 Not Found");
        };
        let mut range = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 {
                return reject(&mut stream, "400 Bad Request");
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some((key, value)) = header.split_once(':')
                && key.eq_ignore_ascii_case("range")
            {
                if range.is_some() || !valid_range(value.trim()) {
                    return reject(&mut stream, "416 Range Not Satisfiable");
                }
                range = Some(value.trim().to_owned());
            }
        }
        if self.done.load(Ordering::Acquire) {
            return Ok(());
        }
        let playlist = name.ends_with(".m3u8");
        let range = if playlist { None } else { range.as_deref() };
        let Ok(response) = self.fetch(name, &path, range) else {
            return reject(&mut stream, "502 Bad Gateway");
        };
        match response.status().as_u16() {
            200 => (),
            206 if range.is_some() => (),
            416 => return reject(&mut stream, "416 Range Not Satisfiable"),
            _ => return reject(&mut stream, "502 Bad Gateway"),
        }
        if playlist {
            let Some(mut body) = manifest(response)? else {
                return reject(&mut stream, "502 Bad Gateway");
            };
            if matches!(self.cuts, Cuts::Listed)
                && !name.ends_with("/master.m3u8")
                && tv_parts::made_up(&body)
                && path.contains(tv_parts::LENGTH)
            {
                let longer = path.replace(tv_parts::LENGTH, tv_parts::LONG);
                let response = self.read(&longer, None).ok();
                let response = response.filter(|response| response.status() == 200);
                let Some(list) = response.map(manifest).transpose()?.flatten() else {
                    return reject(&mut stream, "502 Bad Gateway");
                };
                body = list;
            }
            if !name.ends_with("/master.m3u8") {
                match &self.cuts {
                    Cuts::Here(parts) => body = parts.list(&body).unwrap_or(body),
                    Cuts::Listed => {
                        if let Some(parts) = Parts::listed(&body) {
                            let _ = self.listed.set(parts);
                        }
                    }
                    Cuts::Unknown => (),
                }
            }
            let mut routes = self.routes.lock().unwrap();
            let Ok(mut data) = routes.rewrite(&body, name.ends_with("/master.m3u8")) else {
                drop(routes);
                return reject(&mut stream, "502 Bad Gateway");
            };
            if self.start > 0.0 {
                if name.ends_with("/master.m3u8") {
                    // AVPlayer opens there. Seeking after it has opened makes the server
                    // begin twice.
                    let line = format!(
                        "#EXTM3U\n#EXT-X-START:TIME-OFFSET={:.3},PRECISE=YES",
                        self.start
                    );
                    data = data.replacen("#EXTM3U", &line, 1);
                } else if data.contains("#EXT-X-MAP:")
                    && let Some((name, path)) = routes.first_read(&data, self.start)
                {
                    let mut first = self.first.lock().unwrap();
                    if matches!(*first, First::Unknown) {
                        *first = First::Listed(name, path);
                    }
                }
            }
            drop(routes);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                data.len()
            )?;
            if !head {
                stream.write_all(data.as_bytes())?;
            }
            return Ok(());
        }
        let mime = if name.ends_with(".ts") {
            "video/mp2t"
        } else {
            "video/mp4"
        };
        write!(
            stream,
            "HTTP/1.1 {}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
            response.status()
        )?;
        for h in ["Content-Length", "Content-Range"] {
            if let Some(v) = response.headers().get(h).and_then(|v| v.to_str().ok()) {
                write!(stream, "{h}: {v}\r\n")?;
            }
        }
        write!(stream, "\r\n")?;
        if !head {
            let mut upstream = response.into_body().into_reader();
            let mut buf = [0; 32768];
            while !self.done.load(Ordering::Acquire) {
                let n = upstream.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                stream.write_all(&buf[..n])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const ORIGIN: &str = "https://media.example.test/sub";

    fn load(url: &Uri, target: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect(url.authority().unwrap().as_str()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n"
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn avplayer_gets_local_playlists_and_ranges_without_access_to_credentials() {
        let id = Uuid::new_v4();
        let master = format!(
            "{ORIGIN}/Videos/{}/master.m3u8?api_key=secret&VideoCodec=h264",
            id.simple()
        );
        let (notify, stopped) = mpsc::channel();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let proxy = Proxy::start(ORIGIN, id, &master, at(0.0), Subtitles::default(), move |path, range| {
            seen.lock().unwrap().push((path.to_owned(), range.map(str::to_owned)));
            let reply = Response::builder().header("Set-Cookie", "secret");
            Ok(if path.contains("master.m3u8") {
                reply.body(ureq::Body::builder().data(
                    "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=800000\r\nmain.m3u8?Api_Key=secret&PlaySessionId=abc\r\n"
                )).unwrap()
            } else if path.contains("main.m3u8") {
                reply.body(ureq::Body::builder().data(format!(
                    "#EXTM3U\n#EXT-X-MAP:URI=\"hls1/main/-1.mp4?api_key=secret\"\n#EXTINF:4,\n/sub/Videos/{id}/hls1/main/0.mp4?api_key=secret\n#EXT-X-ENDLIST\n"
                ))).unwrap()
            } else if path.ends_with("-1.mp4") {
                reply.body(ureq::Body::builder().data("init")).unwrap()
            } else {
                reply.status(206).header("Content-Range", "bytes 2-3/8")
                    .header("Content-Length", "2")
                    .body(ureq::Body::builder().data("ab")).unwrap()
            })
        }, move || { let _ = notify.send(()); }).unwrap();
        let url: Uri = proxy.url().parse().unwrap();
        assert_eq!(url.host(), Some("127.0.0.1"));
        assert!(url.path().ends_with("/master.m3u8"));
        assert!(url.query().is_none());
        let root = load(&url, url.path(), "");
        let child = root.lines().last().unwrap();
        assert!(child.starts_with('/') && child.ends_with(".m3u8"));
        let list = load(&url, child, "");
        assert_eq!(list, load(&url, child, ""));
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let part = list.lines().find(|l| l.ends_with(".mp4")).unwrap();
        let first = load(&url, init, "");
        assert!(first.ends_with("\r\n\r\ninit"));
        let segment = load(&url, part, "Range: bytes=2-3\r\nAuthorization: fake\r\n");
        assert!(segment.starts_with("HTTP/1.1 206"));
        assert!(segment.contains("Content-Range: bytes 2-3/8"));
        assert!(segment.ends_with("\r\n\r\nab"));
        for reply in [root.as_str(), &list, &first, &segment] {
            assert!(!reply.contains("secret") && !reply.contains("PlaySessionId"));
        }
        assert!(load(&url, &format!("{part}?extra=bad"), "").starts_with("HTTP/1.1 404"));
        assert!(load(&url, part, "Range: bytes=2-3,4-6\r\n").starts_with("HTTP/1.1 416"));
        let get = calls.lock().unwrap();
        assert_eq!(get.len(), 5);
        assert_eq!(
            get[0].0,
            format!("/Videos/{}/master.m3u8?VideoCodec=h264", id.simple())
        );
        assert_eq!(
            get[1].0,
            format!("/Videos/{id}/main.m3u8?PlaySessionId=abc")
        );
        assert_eq!(get[3].0, format!("/Videos/{id}/hls1/main/-1.mp4"));
        assert_eq!(
            get[4],
            (
                format!("/Videos/{id}/hls1/main/0.mp4"),
                Some("bytes=2-3".to_owned())
            )
        );
        drop(proxy);
        stopped.recv_timeout(Duration::from_secs(3)).unwrap();
        okp_test_fixtures::assert_port_closes(url.authority().unwrap().as_str());
    }

    #[test]
    fn jellyfin_trickplay_does_not_block_the_video_or_expose_its_key() {
        let id = Uuid::new_v4();
        let (sent, received) = mpsc::channel();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                sent.send(path.to_owned()).unwrap();
                let data = if path.ends_with("master.m3u8") {
                    concat!(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4283994,RESOLUTION=1920x800\n",
                        "main.m3u8?MediaSourceId=film\n",
                        "#EXT-X-IMAGE-STREAM-INF:BANDWIDTH=7934,RESOLUTION=320x132,",
                        "CODECS=\"jpeg\",URI=\"Trickplay/320/tiles.m3u8?ApiKey=secret&MediaSourceId=film\"\n"
                    )
                } else {
                    "#EXTM3U\n#EXTINF:4,\nhls1/main/0.ts\n#EXT-X-ENDLIST\n"
                };
                Ok(Response::new(ureq::Body::builder().data(data)))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.starts_with("HTTP/1.1 200"), "{master}");
        assert!(master.contains("#EXT-X-STREAM-INF:BANDWIDTH=4283994"));
        assert!(!master.contains("IMAGE-STREAM") && !master.contains("secret"));
        let child = master.lines().last().unwrap();
        assert!(child.ends_with(".m3u8"));
        assert!(load(&url, child, "").contains(".ts\n#EXT-X-ENDLIST"));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [
                format!("/Videos/{id}/master.m3u8"),
                format!("/Videos/{id}/main.m3u8?MediaSourceId=film"),
            ]
        );
    }

    #[test]
    fn the_subtitles_that_the_server_lists_itself_are_left_out() {
        let id = Uuid::new_v4();
        let (sent, received) = mpsc::channel();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                sent.send(path.to_owned()).unwrap();
                let data = if path.ends_with("master.m3u8") {
                    concat!(
                        "#EXTM3U\n",
                        "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",DEFAULT=YES,",
                        "FORCED=NO,AUTOSELECT=YES,LANGUAGE=\"eng\",",
                        "URI=\"film/Subtitles/2/subtitles.m3u8?SegmentLength=30&ApiKey=secret\"\n",
                        "#EXT-X-STREAM-INF:BANDWIDTH=800000,SUPPLEMENTAL-CODECS=\"dvh1.08.06/db1p\",",
                        "RESOLUTION=1920x800,SUBTITLES=\"subs\",FRAME-RATE=24\n",
                        "main.m3u8?MediaSourceId=film\n",
                        "#EXT-X-STREAM-INF:SUBTITLES=\"subs\",BANDWIDTH=400000\n",
                        "main.m3u8?MediaSourceId=small\n",
                    )
                } else {
                    "#EXTM3U\n#EXTINF:4,\nhls1/main/0.ts\n#EXT-X-ENDLIST\n"
                };
                Ok(Response::new(ureq::Body::builder().data(data)))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.starts_with("HTTP/1.1 200"), "{master}");
        let tags: Vec<_> = master.lines().filter(|l| l.starts_with("#EXT-X")).collect();
        assert_eq!(
            tags,
            [
                "#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1920x800,FRAME-RATE=24,CLOSED-CAPTIONS=NONE",
                "#EXT-X-STREAM-INF:BANDWIDTH=400000,CLOSED-CAPTIONS=NONE",
            ]
        );
        assert!(!master.contains("secret"));
        assert!(load(&url, master.lines().last().unwrap(), "").contains(".ts\n#EXT-X-ENDLIST"));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [
                format!("/Videos/{id}/master.m3u8"),
                format!("/Videos/{id}/main.m3u8?MediaSourceId=small"),
            ]
        );
    }

    #[test]
    fn a_track_that_names_a_web_site_is_in_the_menu_and_the_film_plays() {
        let id = Uuid::new_v4();
        let title = "Subtitles by https://example.org/?api_key=none";
        let source = serde_json::json!({"RunTimeTicks": 1_300_000_000_u64, "MediaStreams": [
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"eng","Title":title},
        ]});
        let start = |list: &'static str| {
            Proxy::start(
                ORIGIN,
                id,
                &format!("/Videos/{id}/master.m3u8"),
                at(22.0),
                Subtitles::of(
                    &source,
                    "edition",
                    super::super::tv_subtitles::Clock::Film,
                    false,
                ),
                move |_, _| Ok(Response::new(ureq::Body::builder().data(list))),
                || {},
            )
            .unwrap()
        };
        let proxy = start("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmain.m3u8?ApiKey=secret\n");
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.starts_with("HTTP/1.1 200"), "{master}");
        assert!(
            master.contains(&format!("NAME=\"English · {title}\"")),
            "{master}"
        );
        assert!(!master.contains("secret"));
        // An address of the server itself is refused as before.
        for line in [
            "#EXT-X-NOTE:https://media.test/",
            "#EXT-X-NOTE:ApiKey=secret",
        ] {
            let list = format!("#EXTM3U\n{line}\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmain.m3u8\n");
            let proxy = start(list.leak());
            let url = proxy.url().parse::<Uri>().unwrap();
            assert!(
                load(&url, url.path(), "").starts_with("HTTP/1.1 502"),
                "{line}"
            );
        }
    }

    #[test]
    fn closed_captions_that_the_server_lists_are_not_denied() {
        let id = Uuid::new_v4();
        let list = concat!(
            "#EXTM3U\n",
            "#EXT-X-MEDIA:TYPE=CLOSED-CAPTIONS,GROUP-ID=\"cc\",NAME=\"English\",INSTREAM-ID=\"CC1\"\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=800000,CLOSED-CAPTIONS=\"cc\"\n",
            "main.m3u8?MediaSourceId=film\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=400000\n",
            "main.m3u8?MediaSourceId=small\n",
        );
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |_, _| Ok(Response::new(ureq::Body::builder().data(list))),
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.contains("INSTREAM-ID=\"CC1\""), "{master}");
        assert!(
            master.contains("BANDWIDTH=800000,CLOSED-CAPTIONS=\"cc\"\n"),
            "{master}"
        );
        assert!(!master.contains("CLOSED-CAPTIONS=NONE"), "{master}");
    }

    #[test]
    fn a_chosen_track_is_read_once_and_a_refused_one_leaves_the_film_playing() {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let source = serde_json::json!({"RunTimeTicks": 1_300_000_000_u64, "MediaStreams": [
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"rus"},
            {"Type":"Subtitle","Index":5,"Codec":"subrip","Language":"heb"},
        ]});
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::of(
                &source,
                "edition",
                super::super::tv_subtitles::Clock::Film,
                false,
            ),
            move |path, _| {
                seen.lock().unwrap().push(path.to_owned());
                if path.contains("/Subtitles/5/") {
                    return Err(Failure::Unavailable);
                }
                let data = if path.contains("/Subtitles/2/") {
                    "1\n00:01:01,000 --> 00:01:02,500\nПривет\n"
                } else {
                    film(path)
                };
                Ok(Response::new(ureq::Body::builder().data(data)))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.contains("NAME=\"Russian\"") && master.contains("NAME=\"Hebrew\""));
        let stream = master.lines().find(|l| l.starts_with("#EXT-X-STREAM-INF"));
        assert!(
            stream
                .unwrap()
                .ends_with(",SUBTITLES=\"subs\",CLOSED-CAPTIONS=NONE"),
            "{master}"
        );
        let lists: Vec<_> = master
            .lines()
            .filter_map(|l| l.strip_prefix("#EXT-X-MEDIA:")?.split("URI=\"").nth(1))
            .map(|uri| uri.trim_end_matches('"').to_owned())
            .collect();
        assert_eq!(asked.lock().unwrap().len(), 1, "nobody chose a track yet");
        let part = |list: &str, at: usize| {
            let list = load(&url, list, "User-Agent: player\r\n");
            assert!(list.starts_with("HTTP/1.1 200"), "{list}");
            let part = list.lines().filter(|l| l.ends_with(".vtt")).nth(at);
            load(&url, part.unwrap(), "")
        };
        assert!(!part(&lists[0], 0).contains("Привет"));
        for _ in 0..200 {
            if !proxy.subtitles().loading {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let second = part(&lists[0], 1);
        assert!(
            second.ends_with("00:01:01.000 --> 00:01:02.500\nПривет\n\n"),
            "{second}"
        );
        let refused = part(&lists[1], 0);
        assert!(
            refused.starts_with("HTTP/1.1 200") && !refused.contains("-->"),
            "{refused}"
        );
        assert!(load(&url, master.lines().last().unwrap(), "").contains("#EXT-X-ENDLIST"));
        let asked = asked.lock().unwrap();
        let texts = asked.iter().filter(|path| path.contains("/Subtitles/2/"));
        assert_eq!(
            texts.collect::<Vec<_>>(),
            [&format!(
                "/Videos/{}/edition/Subtitles/2/0/Stream.srt",
                id.simple()
            )]
        );
        assert!(load(&url, &lists[0].replace("subtitles-0", "subtitles-9"), "").contains("404"));
    }

    fn at(start: f64) -> Opening {
        Opening {
            start,
            cuts: Cuts::Unknown,
        }
    }

    /// A part from which the server would count wrong is asked for after an earlier one, also when
    /// it is the first that is played.
    #[test]
    fn the_server_reaches_a_part_between_close_key_frames_from_an_earlier_one() {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let parts = Parts::of(vec![0.0, 5.0, 9.0, 9.4, 14.0], 20.0).unwrap();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            Opening {
                start: 0.0,
                cuts: Cuts::Here(parts),
            },
            Subtitles::default(),
            move |path, _| {
                if let Some((_, part)) = path.split_once("hls1/main/") {
                    seen.lock()
                        .unwrap()
                        .push(part.split('.').next().unwrap().to_owned());
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || (),
        )
        .unwrap();
        let get = |uri: &str| {
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .build()
                .new_agent();
            let mut response = agent.get(uri).call().unwrap();
            response.body_mut().read_to_string().unwrap()
        };
        let origin = &proxy.url()[..proxy.url()[7..].find('/').unwrap() + 7];
        let master = get(proxy.url());
        let list = get(&format!("{origin}{}", master.lines().last().unwrap()));
        let paths: Vec<_> = list.lines().filter(|line| line.starts_with('/')).collect();
        assert_eq!(paths.len(), 5, "{list}");
        for (part, expected) in [(1, vec!["1"]), (2, vec!["1", "2"]), (3, vec!["3"])] {
            asked.lock().unwrap().clear();
            assert_eq!(get(&format!("{origin}{}", paths[part])), "part");
            assert_eq!(*asked.lock().unwrap(), expected);
        }
    }

    #[test]
    fn a_player_that_is_gone_asks_for_no_part_after_the_earlier_one() {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let (reached, at_earlier) = std::sync::mpsc::channel();
        let (go_on, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            Opening {
                start: 0.0,
                cuts: Cuts::Here(Parts::of(vec![0.0, 5.0, 9.0, 9.4, 14.0], 20.0).unwrap()),
            },
            Subtitles::default(),
            move |path, _| {
                if let Some((_, part)) = path.split_once("hls1/main/") {
                    let part = part.split('.').next().unwrap().to_owned();
                    seen.lock().unwrap().push(part.clone());
                    if part == "1" {
                        reached.send(()).unwrap();
                        held.lock().unwrap().recv().unwrap();
                    }
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || (),
        )
        .unwrap();
        let get = |uri: &str| {
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .build()
                .new_agent();
            let mut response = agent.get(uri).call()?;
            response.body_mut().read_to_string()
        };
        let origin = proxy.url()[..proxy.url()[7..].find('/').unwrap() + 7].to_owned();
        let master = get(proxy.url()).unwrap();
        let list = get(&format!("{origin}{}", master.lines().last().unwrap())).unwrap();
        let path = list.lines().filter(|line| line.starts_with('/')).nth(2);
        let part = format!("{origin}{}", path.unwrap());
        std::thread::scope(|scope| {
            let player = scope.spawn(|| get(&part));
            at_earlier.recv().unwrap();
            drop(proxy);
            go_on.send(()).unwrap();
            assert!(player.join().unwrap().is_err());
        });
        assert_eq!(*asked.lock().unwrap(), ["1"]);
    }

    /// What Jellyfin 12.4 answers for a copied HDR film.
    fn film(path: &str) -> &'static str {
        if path.contains("master.m3u8") {
            concat!(
                "#EXTM3U\r\n",
                "#EXT-X-STREAM-INF:BANDWIDTH=20640000,AVERAGE-BANDWIDTH=20640000,VIDEO-RANGE=PQ,",
                "CODECS=\"hvc1.2.4.L153.B0,ec-3\",SUPPLEMENTAL-CODECS=\"dvh1.08.06/db1p\",",
                "RESOLUTION=3840x2160,FRAME-RATE=23.976\r\n",
                "main.m3u8?VideoCodec=h264,hevc&hevc-rangetype=SDR,HDR10&ApiKey=secret\r\n",
                "#EXT-X-STREAM-INF:BANDWIDTH=20640000,VIDEO-RANGE=SDR,CODECS=\"avc1.640033,ec-3\"\r\n",
                "main.m3u8?VideoCodec=h264&AllowVideoStreamCopy=false\r\n"
            )
        } else if path.contains("main.m3u8") {
            concat!(
                "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:11\n",
                "#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI=\"hls1/main/-1.mp4?a=1&runtimeTicks=0\"\n",
                "#EXTINF:10.500000, nodesc\nhls1/main/0.mp4?a=1&runtimeTicks=0\n",
                "#EXTINF:6.000000, nodesc\nhls1/main/1.mp4?a=1&runtimeTicks=105000000\n",
                "#EXTINF:6.000000, nodesc\nhls1/main/2.mp4?a=1&runtimeTicks=165000000\n#EXT-X-ENDLIST\n"
            )
        } else if path.contains("/-1.mp4") {
            "init"
        } else {
            "part"
        }
    }

    type Asked = Arc<Mutex<Vec<String>>>;

    fn play_film(start: f64) -> (Proxy, Uri, Asked) {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let master = format!("/Videos/{id}/master.m3u8");
        let get = move |path: &str, _: Option<&str>| {
            let name = path.split('?').next().unwrap().rsplit('/').next().unwrap();
            seen.lock().unwrap().push(name.to_owned());
            Ok(Response::new(ureq::Body::builder().data(film(path))))
        };
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &master,
            at(start),
            Subtitles::default(),
            get,
            || {},
        )
        .unwrap();
        let url = proxy.url().parse().unwrap();
        (proxy, url, asked)
    }

    #[test]
    fn an_hdr_copy_keeps_its_labels_and_loses_the_encoded_twin() {
        let (_proxy, url, _) = play_film(0.0);
        let master = load(&url, url.path(), "");
        let line = "#EXT-X-STREAM-INF:BANDWIDTH=20640000,AVERAGE-BANDWIDTH=20640000,VIDEO-RANGE=PQ,\
            CODECS=\"hvc1.2.4.L153.B0,ec-3\",RESOLUTION=3840x2160,FRAME-RATE=23.976,CLOSED-CAPTIONS=NONE";
        assert!(master.lines().any(|found| found == line), "{master}");
        assert_eq!(master.matches("#EXT-X-STREAM-INF").count(), 1);
        assert!(!master.contains("SDR") && !master.contains("secret"));
        assert!(!master.contains("EXT-X-START"));
    }

    #[test]
    fn resuming_starts_the_server_once_at_the_right_segment() {
        let (proxy, url, asked) = play_film(22.0);
        let master = load(&url, url.path(), "");
        assert!(master.contains("#EXTM3U\n#EXT-X-START:TIME-OFFSET=22.000,PRECISE=YES\n"));
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let parts: Vec<_> = list.lines().filter(|l| l.starts_with('/')).collect();
        assert!(load(&url, init, "").ends_with("init"));
        // 22 s less the target duration of 11 s is in the second segment.
        // AVPlayer's own request gets the answer that already waits, once.
        assert!(load(&url, parts[1], "").ends_with("part"));
        assert_eq!(
            *asked.lock().unwrap(),
            ["master.m3u8", "main.m3u8", "1.mp4", "-1.mp4"]
        );
        assert!(load(&url, parts[1], "").ends_with("part"));
        assert_eq!(asked.lock().unwrap().last().unwrap(), "1.mp4");
        let times = proxy.times();
        assert!(times.master.is_some() && times.playlist.is_some());
        assert!(times.init.is_some() && times.segment.is_some());

        let (_proxy, url, asked) = play_film(0.0);
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        load(&url, init, "");
        assert_eq!(asked.lock().unwrap().last().unwrap(), "-1.mp4");
        assert_eq!(
            asked.lock().unwrap().len(),
            3,
            "from the start nothing is asked ahead"
        );
    }

    #[test]
    fn playlists_cannot_expand_the_authenticated_origin_or_item() {
        let id = Uuid::new_v4();
        let mut routes = Routes {
            subtitles: Arc::default(),
            origin: ORIGIN.parse().unwrap(),
            item: id,
            prefix: Uuid::new_v4(),
            bytes: 0,
            paths: HashMap::new(),
        };
        let master = format!("/Videos/{id}/master.m3u8");
        for server in [
            "https://other.example.test/sub",
            "http://media.example.test/sub",
            "https://media.example.test",
            "https://media.example.test:8443/sub",
            "//media.example.test/sub",
        ] {
            assert!(routes.register(&format!("{server}{master}"), true).is_err());
        }
        assert!(routes.register(&master, true).is_ok());
        assert!(routes.register("hls1/main/42.ts", false).is_ok());
        for path in [
            "../main.m3u8",
            "%2e%2e/main.m3u8",
            "hls1/main/../../0.ts",
            "http://other.example.test/main.m3u8",
            "main.m3u8?api%5fkey=secret",
            "//other.example.test/main.m3u8",
            "/System/Info",
            "main.m3u8#fragment",
        ] {
            assert!(
                routes
                    .rewrite(&format!("#EXTM3U\n{path}\n"), false)
                    .is_err()
            );
            assert!(
                routes
                    .rewrite(&format!("#EXTM3U\n#EXT-X-MAP:URI=\"{path}\"\n"), false)
                    .is_err()
            );
            let sound = format!("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"{path}\"\n");
            assert!(routes.rewrite(&sound, false).is_err());
        }
        let other = Uuid::new_v4();
        assert!(
            routes
                .register(&format!("{ORIGIN}/Videos/{other}/main.m3u8"), false)
                .is_err()
        );
    }

    #[test]
    fn upstream_errors_are_never_forwarded() {
        let id = Uuid::new_v4();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            |_, _| {
                Ok(Response::builder()
                    .status(302)
                    .header("Location", "https://example.test/secret")
                    .body(ureq::Body::builder().data("secret"))
                    .unwrap())
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let reply = load(&url, url.path(), "");
        assert!(reply.starts_with("HTTP/1.1 502") && !reply.contains("secret"));
    }
}
