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
    collections::{BTreeSet, HashMap},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use ureq::http::{Response, Uri};
use uuid::Uuid;

const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
const MAX_ROUTES: usize = 32768;
const MAX_SUBTITLES: u64 = 16 * 1024 * 1024;
pub(super) type Get =
    dyn Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure> + Send + Sync;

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
    /// Lets the server begin another copy for the next part that is asked for, and end this one. It
    /// may not wait for the server.
    /// Where it cannot, a part waits until the copy that runs is there.
    pub(super) anew: Option<Anew>,
}

/// It returns what asks the new copy, and no other one, and the thread that ends the copy before.
pub(super) type Anew = Box<dyn Fn() -> (Arc<Get>, Option<thread::JoinHandle<()>>) + Send + Sync>;

pub(super) struct Proxy {
    times: Arc<Mutex<Times>>,
    subtitles: Arc<Subtitles>,
    url: String,
    done: Arc<AtomicBool>,
    session: Arc<Session>,
    listener: thread::JoinHandle<()>,
}

impl Proxy {
    pub(super) fn start(
        origin: &str,
        item: Uuid,
        master: &str,
        Opening { start, cuts, anew }: Opening,
        subtitles: Subtitles,
        get: impl Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure>
        + Send
        + Sync
        + 'static,
        stop: impl Fn() + Send + Sync + 'static,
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
        let master_name = routes.register(master, true)?;
        let master_path = routes
            .paths
            .get(&master_name)
            .cloned()
            .ok_or(Failure::InvalidReply)?;
        let url = format!("http://{local}{master_name}");
        let start = if start.is_finite() {
            start.max(0.0)
        } else {
            0.0
        };
        let start = match &cuts {
            Cuts::Here(parts) => parts.opening(start),
            // The list of the server comes after the player was told where to open.
            Cuts::Listed | Cuts::Unknown => start,
        };
        let done = Arc::new(AtomicBool::new(false));
        let prime_cv = Arc::new(Condvar::new());
        let first_cv = Arc::new(Condvar::new());
        let stop: Arc<dyn Fn() + Send + Sync> = Arc::new(stop);
        let mut initial_prime = Prime::default();
        initial_prime
            .playlists
            .insert(master_name.clone(), Slot::Pending);
        let session = Arc::new(Session {
            routes: Mutex::new(routes),
            done: done.clone(),
            get: Mutex::new(Arc::new(get)),
            stop: Arc::clone(&stop),
            start,
            cuts,
            listed: OnceLock::new(),
            asking: Mutex::default(),
            anew,
            ends: Mutex::default(),
            first: Mutex::default(),
            first_cv: Arc::clone(&first_cv),
            prime: Mutex::new(initial_prime),
            prime_cv: Arc::clone(&prime_cv),
            times: Arc::default(),
            subtitles: Arc::clone(&subtitles),
        });
        let times = Arc::clone(&session.times);
        let primer = Arc::clone(&session);
        let drop_session = Arc::clone(&session);
        let worker = thread::Builder::new()
            .name("tv-hls".into())
            .spawn(move || {
                while !session.done.load(Ordering::Acquire) {
                    match socket.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nodelay(true);
                            // Only the listener, primer and active requests own this Arc.
                            // One for each press of a series of jumps may still wait.
                            if Arc::strong_count(&session) <= MOST_REQUESTS {
                                let request = session.clone();
                                let _ = thread::Builder::new().name("tv-hls-get".into()).spawn(
                                    move || {
                                        let _ = request.serve(stream);
                                    },
                                );
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            let ms = if session.times.lock().unwrap().segment.is_none() {
                                2
                            } else {
                                15
                            };
                            thread::park_timeout(Duration::from_millis(ms));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                session.shutdown();
                drop(socket);
                stop();
            })
            .map_err(|_| Failure::Unavailable)?;
        let master_for_cancel = master_name.clone();
        let cancel_session = Arc::clone(&primer);
        if thread::Builder::new()
            .name("tv-hls-prime".into())
            .spawn(move || {
                primer.prime(master_name, master_path);
            })
            .is_err()
        {
            cancel_session.cancel_primed_master(&master_for_cancel);
        }
        Ok(Self {
            times,
            subtitles,
            url,
            done,
            session: drop_session,
            listener: worker,
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn times(&self) -> Times {
        *self.times.lock().unwrap()
    }

    pub(super) fn ask_again_for_subtitles(&self) {
        self.subtitles.ask_again();
    }

    pub(super) fn subtitles(&self) -> Report {
        self.subtitles.report()
    }
}

impl Proxy {
    /// Whether the server has ended what it did for a film after [`Self::end`], also for the parts
    /// that were still asked for. An app that is put to sleep before sends none of that, and the
    /// server copies on.
    pub(super) fn is_over(&self) -> bool {
        // Only this one is left of those that hold the session: no request, and not the listener.
        self.listener.is_finished()
            && Arc::strong_count(&self.session) == 1
            && self
                .session
                .ends
                .lock()
                .unwrap()
                .iter()
                .all(|end| end.is_finished())
    }

    /// Closes the film. It does not wait for the server.
    pub(super) fn end(&self) {
        self.done.store(true, Ordering::Release);
        {
            let _guard = self.session.prime.lock().unwrap();
            self.session.prime_cv.notify_all();
        }
        {
            let _guard = self.session.first.lock().unwrap();
            self.session.first_cv.notify_all();
        }
        self.listener.thread().unpark();
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.end();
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
                // The lengths are rounded, and a part that ends right there is not read.
                if end > start + 1e-4 {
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
    /// Currently being fetched ahead of AVPlayer.
    InFlight(String),
    /// The server answered. The body still streams.
    Waiting(String, Response<ureq::Body>),
    Spent,
}

#[derive(Clone)]
enum Slot<T> {
    Pending,
    Ready(T),
    /// One-shot failure handed to the waiting player request as 502, then removed.
    Failed,
}

#[derive(Default)]
struct Prime {
    playlists: HashMap<String, Slot<String>>,
    init: HashMap<String, Slot<Vec<u8>>>,
}

/// Where the player and the copy are, to tell a jump from playing on.
#[derive(Default)]
struct Asking {
    /// The last part that was asked for.
    last: usize,
    /// How far the copy that runs is known to be: a part that has come, or the one that it began
    /// with. None before the first part.
    copy: Option<usize>,
    /// The part that the copy which runs began with.
    from: usize,
    /// The first part whose cut is wrong for the current start, if computed.
    cut_limit: Option<usize>,
    /// What has come of this play session. The server has those parts from beginning to end.
    came: BTreeSet<usize>,
    /// How far the copy is when the next one in line gets its turn.
    reached: Option<usize>,
    /// What this play session has still to answer, in the order in which it was asked for.
    open: Vec<usize>,
    /// Exact upstream URLs for pending segments, including when no keyframe index exists.
    paths: HashMap<usize, String>,
    /// How often another copy was begun for a jump.
    restarts: usize,
    /// The requests for the copy that runs.
    line: Arc<Line>,
}

impl Asking {
    /// `begins`: the part that a copy for `part` begins with, itself or an earlier one.
    fn ask(&mut self, part: usize, begins: usize, far: usize) {
        self.last = part;
        self.goes_to(part, begins, far);
    }

    /// The server is about to be asked for `part`, by the player or once more after its copy was
    /// replaced.
    fn goes_to(&mut self, part: usize, begins: usize, far: usize) {
        // The server begins there by itself, for the first part and for one that is far ahead of
        // the copy, or of where that goes on after a jump that has not been answered yet.
        if self
            .copy
            .is_none_or(|copy| part > copy.max(self.from) + far)
        {
            self.from = begins;
        }
        self.copy.get_or_insert(part);
    }

    /// Whether the server would have to go back for this part. It does that among the files of the
    /// copy before, and gives out a part as soon as it has a file of that one and of the next: what
    /// ffmpeg is still writing then comes cut short, or empty (#1832).
    fn is_behind(&self, part: usize, begins: usize) -> bool {
        let has_come = self.came.contains(&part) && self.came.contains(&begins);
        self.copy.is_some() && begins < self.from && !has_come
    }

    /// The parts to ask for before `part`, where ffmpeg would count wrong if it began there: from
    /// `begins` on, or from where the copy is by then. The server goes on to a part that is up to
    /// `far` ahead, and begins at one that is further.
    fn way(&mut self, part: usize, begins: usize, far: usize) -> Vec<usize> {
        let first = match self.reached {
            _ if self.came.contains(&part) => part,
            Some(reached) if self.from <= begins && begins <= reached => reached + far,
            _ => begins,
        };
        self.reached = self.reached.max(Some(part));
        (first..part).step_by(far.max(1)).collect()
    }

    /// Another copy begins, in a play session without any files.
    fn begin(&mut self, part: usize, begins: usize) {
        self.forget();
        (self.copy, self.from) = (Some(part), begins);
    }

    /// The next part that is asked for begins another copy, whichever that is.
    fn forget(&mut self) {
        *self = Self {
            last: self.last,
            restarts: self.restarts + 1,
            ..Self::default()
        };
    }

    /// Whether the player still wants `part`: it is the last one that it asked for, or that follows.
    /// It drops the one before when it jumps again, as it does many times a second under a finger,
    /// and the server would go there for it.
    fn wants(&self, part: usize) -> bool {
        (part..=part + NEAR).contains(&self.last)
    }

    /// Whether to ask for `part` again when it failed or its copy was ended. The player asks for a
    /// row of parts at once, and they are noted in any order.
    fn wants_again(&self, part: usize) -> bool {
        self.last.abs_diff(part) < ROW
    }

    /// Whether `part` follows one that was asked for before it, that the player still wants and that
    /// may begin another copy itself. A copy for `part` would begin too far on for that one.
    fn follows(&self, part: usize, far: usize) -> bool {
        let mut before = self.open.iter().take_while(|open| **open != part);
        before.any(|open| {
            (open + 1..=open + NEAR).contains(&part)
                && self.wants(*open)
                && self.patience(*open, far).is_some()
        })
    }

    /// How long to wait for `part`. None if the copy that runs is about to get there.
    fn patience(&self, part: usize, far: usize) -> Option<Duration> {
        let ahead = part.saturating_sub(self.copy?);
        // The server answers one part after another, also with one that it has: that waits until the
        // copy gets to the one which the player jumped away from.
        let copy = self.copy?;
        // Some in a row are a film that plays on. They wait for each other, in whatever order they
        // have come.
        let row = (copy + 1..=copy + ROW).take_while(|at| self.open.contains(at));
        let row = row.last().unwrap_or(copy);
        let is_held_up =
            |open: &usize| *open > part.max(row) && (*open > part + NEAR || *open > copy + NEAR);
        // What was asked for after this part waits for it, and not the other way round.
        let mut before = self.open.iter().take_while(|open| **open != part);
        let is_held_up = before.any(is_held_up);
        if ahead <= NEAR && is_held_up {
            Some(JUMP_WAITS)
        } else if ahead <= NEAR || part <= row {
            None
        } else if ahead <= far {
            Some(JUMP_WAITS)
        } else {
            Some(FAR_JUMP_WAITS)
        }
    }
}

/// So many parts the player asks for ahead of one that has not come yet.
const NEAR: usize = 2;
/// So many in a row are playback. More of them are quick steps ahead, which look the same.
const ROW: usize = 4;
/// How long a part may take after a jump. One that the server has comes at once. For another one, up
/// to [`far`] parts ahead whatever their length, it waits until the copy that runs gets there: that
/// can be minutes of the film (#1832). A new copy takes a second or two.
const JUMP_WAITS: Duration = Duration::from_millis(600);
/// Further ahead than that the server begins another copy by itself, unless the one that runs is
/// close by then. Its first part takes about a second where the server copies slowly.
const FAR_JUMP_WAITS: Duration = Duration::from_millis(1500);
/// How often a part is asked for that does not come, or for which another copy has begun.
const TRIES: usize = 4;
const TRY_AGAIN: Duration = Duration::from_millis(300);
/// A server that takes longer than this to fail is not asked again.
const TRIES_LAST: Duration = Duration::from_secs(3);
/// How many requests of the player may wait at the same time.
const MOST_REQUESTS: usize = 32;

/// `24 / SegmentLength` parts in Jellyfin 12.4.
fn far(path: &str) -> usize {
    if path.contains(tv_parts::LONG) { 4 } else { 24 }
}

/// The requests for one copy, in the order in which they were decided. The part that it begins with
/// has to be the first one at the server: any other one would begin it further on.
#[derive(Default)]
struct Line {
    /// The number of the next one, and those that wait or are being answered.
    waiting: Mutex<(usize, BTreeSet<usize>)>,
    moved: Condvar,
}

/// A place in it. The next one moves up when this is dropped.
struct Place {
    line: Arc<Line>,
    number: usize,
}

impl Place {
    fn last(line: &Arc<Line>) -> Self {
        let mut waiting = line.waiting.lock().unwrap();
        let number = waiting.0;
        waiting.0 += 1;
        waiting.1.insert(number);
        Self {
            line: Arc::clone(line),
            number,
        }
    }

    fn wait(&self) {
        let waiting = self.line.waiting.lock().unwrap();
        let is_later = |waiting: &mut (usize, BTreeSet<usize>)| {
            waiting.1.first().is_some_and(|first| *first < self.number)
        };
        drop(self.line.moved.wait_while(waiting, is_later).unwrap());
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.line.waiting.lock().unwrap().1.remove(&self.number);
        self.line.moved.notify_all();
    }
}

/// One request for a part, and the copy that it is for.
struct Attempt {
    /// [`Asking::restarts`] of that copy.
    restarts: usize,
    patience: Option<Duration>,
    /// When the server was asked last. Neither the line nor an earlier part counts.
    asked: Arc<Mutex<Option<Instant>>>,
    /// See [`Asking::way`].
    way: Vec<String>,
    /// It asks in its turn, and that lasts as long as this: an earlier part and the one that is
    /// wanted belong together.
    get: Arc<Get>,
}

impl Attempt {
    /// It waits as long as it takes, and begins no other copy.
    fn patient_if(mut self, is_last: bool) -> Self {
        self.patience = self.patience.filter(|_| !is_last);
        self
    }
}

#[allow(clippy::large_enum_variant)] // it is taken apart at once
enum Answer {
    Came(Result<Response<ureq::Body>, Failure>),
    /// It took too long, and another copy has begun for this part.
    Anew(Attempt),
    /// Another copy has begun for another part.
    Ended,
}

/// A part that the copy which runs may not reach soon.
struct Jump {
    part: usize,
    /// As in [`Asking::ask`].
    begins: usize,
    far: usize,
    /// [`Asking::restarts`] when it was asked for.
    restarts: usize,
    patience: Duration,
}

struct Session {
    /// Seconds from the start of the video.
    start: f64,
    cuts: Cuts,
    /// The parts of the server's list, once it has come.
    listed: OnceLock<Parts>,
    asking: Mutex<Asking>,
    anew: Option<Anew>,
    /// They end the copies before this one.
    ends: Mutex<Vec<thread::JoinHandle<()>>>,
    first: Mutex<First>,
    first_cv: Arc<Condvar>,
    prime: Mutex<Prime>,
    prime_cv: Arc<Condvar>,
    times: Arc<Mutex<Times>>,
    subtitles: Arc<Subtitles>,
    routes: Mutex<Routes>,
    done: Arc<AtomicBool>,
    /// It asks the copy that runs. It changes under the lock of `asking`.
    get: Mutex<Arc<Get>>,
    stop: Arc<dyn Fn() + Send + Sync>,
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

    /// As [`Self::call_upstream`], for a part of the film. One from which ffmpeg would count wrong
    /// is asked for after an earlier one, of the same copy.
    fn read(&self, path: &str, range: Option<&str>) -> Result<Response<ureq::Body>, Failure> {
        let Some(part) = tv_parts::number(path) else {
            return self.call_upstream(path, range);
        };
        let far = far(path);
        let earlier = self.parts().and_then(|parts| parts.before(path));
        let begins = earlier.as_deref().and_then(tv_parts::number);
        let begins = begins.unwrap_or(part);
        // Again for each copy that is begun meanwhile, for this part or for one beside it.
        let mut next = self.first_attempt(part, begins, far, path);
        // How often it has failed, and how often its copy was replaced.
        let (mut failed, mut replaced) = (0, 0);
        loop {
            let attempt = next.take();
            let Some(attempt) = attempt.or_else(|| self.attempt(part, begins, far, path)) else {
                break;
            };
            let Attempt {
                restarts,
                patience,
                asked,
                way,
                get,
            } = attempt;
            let mut jump = patience.map(|patience| Jump {
                part,
                begins,
                far,
                restarts,
                patience,
            });
            let mut is_reached = true;
            for earlier in &way {
                match self.after_a_jump(&get, earlier, None, jump.take()) {
                    // ffmpeg is past it when all of it is here.
                    Answer::Came(Ok(response)) => {
                        is_reached = response.status().is_success() && self.reads_all(response);
                    }
                    Answer::Came(Err(_)) | Answer::Ended => is_reached = false,
                    Answer::Anew(attempt) => {
                        is_reached = false;
                        replaced += 1;
                        next = Some(attempt.patient_if(replaced >= TRIES));
                    }
                }
                if !is_reached {
                    break;
                }
            }
            if next.is_some() {
                continue;
            }
            let mut answer = None;
            if is_reached {
                match self.after_a_jump(&get, path, range, jump) {
                    Answer::Came(response) => answer = Some(response),
                    Answer::Ended => {}
                    Answer::Anew(attempt) => {
                        replaced += 1;
                        next = Some(attempt.patient_if(replaced >= TRIES));
                        continue;
                    }
                }
            }
            let has_come = matches!(&answer, Some(Ok(response)) if response.status().is_success());
            let mut asking = self.asking.lock().unwrap();
            if asking.restarts == restarts {
                if has_come {
                    if let Some(at) = asking.open.iter().position(|open| *open == part) {
                        asking.open.remove(at);
                        if !asking.open.contains(&part) {
                            asking.paths.remove(&part);
                        }
                    }
                    asking.copy = asking.copy.max(Some(part));
                    asking.came.extend([begins, part]);
                    return answer.unwrap_or(Err(Failure::Unavailable));
                }
                let is_wanted = asking.wants_again(part) && !self.done.load(Ordering::Acquire);
                let can_begin = self.anew.is_some() || begins < part;
                failed += 1;
                let since = asked
                    .lock()
                    .unwrap()
                    .map_or(Duration::ZERO, |at| at.elapsed());
                if failed < TRIES && can_begin && is_wanted && since < TRIES_LAST {
                    // It keeps its place. The server may not have begun yet, and the next one in
                    // line would begin the copy further on.
                    drop(asking);
                    next = Some(Attempt {
                        restarts,
                        patience,
                        asked,
                        way,
                        get,
                    });
                    thread::sleep(TRY_AGAIN);
                    continue;
                }
                self.lose(&mut asking);
                return answer.unwrap_or(Err(Failure::Unavailable));
            }
            // The copy that it waited for was ended. The server gives out what ffmpeg has written of
            // the part by then as if it was all.
            replaced += 1;
            if replaced > TRIES || !asking.wants_again(part) {
                break;
            }
        }
        Err(Failure::Unavailable)
    }

    /// Which copy to ask for `part`. A new one if the part is behind the one that runs. None if the
    /// player does not want it any more.
    fn attempt(&self, part: usize, begins: usize, far: usize, path: &str) -> Option<Attempt> {
        self.decide(&mut self.asking.lock().unwrap(), part, begins, far, path)
    }

    /// The player asks for `part`. No other request comes between that and its place in line.
    fn first_attempt(&self, part: usize, begins: usize, far: usize, path: &str) -> Option<Attempt> {
        let mut asking = self.asking.lock().unwrap();
        if self.parts().is_some_and(Parts::rotates) && self.anew.is_some() {
            asking.last = part;
        } else {
            asking.ask(part, begins, far);
        }
        self.decide(&mut asking, part, begins, far, path)
    }

    fn decide(
        &self,
        asking: &mut Asking,
        part: usize,
        begins: usize,
        far: usize,
        path: &str,
    ) -> Option<Attempt> {
        if self.done.load(Ordering::Acquire) {
            return None;
        }
        let rotates = self.parts().filter(|parts| parts.rotates());
        let needs_cut =
            asking.cut_limit.is_some_and(|limit| part >= limit) && !asking.came.contains(&part);
        if let Some(anew) = &self.anew
            && (asking.is_behind(part, begins) || needs_cut)
        {
            if !asking.wants(part) {
                return None;
            }
            self.begin(asking, anew, part, begins);
        }
        let previous_start = asking.copy.map(|_| asking.from);
        asking.goes_to(part, begins, far);
        if let Some(parts) = rotates
            && previous_start != Some(asking.from)
        {
            // Jellyfin can move its copy forward on its own. Until we explicitly rotate it,
            // keep the older bound as well: the original copy may still be running.
            asking.cut_limit = match (asking.cut_limit, parts.copy_limit(asking.from)) {
                (Some(before), Some(after)) => Some(before.min(after)),
                (before, after) => before.or(after),
            };
        }
        Some(self.in_line(asking, part, begins, far, path))
    }

    fn in_line(
        &self,
        asking: &mut Asking,
        part: usize,
        begins: usize,
        far: usize,
        path: &str,
    ) -> Attempt {
        asking.open.push(part);
        asking.paths.entry(part).or_insert_with(|| path.to_owned());
        let (get, place) = (self.get(), Place::last(&asking.line));
        let asked = Arc::<Mutex<Option<Instant>>>::default();
        Attempt {
            restarts: asking.restarts,
            patience: asking.patience(part, far),
            asked: Arc::clone(&asked),
            way: asking
                .way(part, begins, far)
                .into_iter()
                .filter_map(|at| self.parts().and_then(|parts| parts.address(path, at)))
                .collect(),
            get: Arc::new(move |path: &str, range: Option<&str>| {
                place.wait();
                *asked.lock().unwrap() = Some(Instant::now());
                get(path, range)
            }),
        }
    }

    /// Under the lock of `asking`, so that a request is never for one copy and asked of another.
    fn begin(&self, asking: &mut Asking, anew: &Anew, part: usize, begins: usize) {
        asking.begin(part, begins);
        asking.cut_limit = self.parts().and_then(|parts| parts.copy_limit(begins));
        self.renew(anew);
    }

    /// Nobody knows where the server has begun, after a part that did not come. Whatever is asked
    /// for next begins another copy, and so does what waits in line now.
    fn lose(&self, asking: &mut Asking) {
        if self.done.load(Ordering::Acquire) {
            return; // the copy is being ended
        }
        if let Some(anew) = &self.anew {
            asking.forget();
            self.renew(anew);
        } else {
            asking.open.clear();
            asking.paths.clear();
            asking.reached = None;
        }
    }

    fn renew(&self, anew: &Anew) {
        let (get, end) = anew();
        *self.get.lock().unwrap() = get;
        let mut ends = self.ends.lock().unwrap();
        ends.retain(|end| !end.is_finished());
        ends.extend(end);
    }

    fn get(&self) -> Arc<Get> {
        Arc::clone(&self.get.lock().unwrap())
    }

    /// Whether the whole answer has come, and is not empty, and the film is still open.
    fn reads_all(&self, response: Response<ureq::Body>) -> bool {
        let mut body = response.into_body().into_reader();
        let mut buf = [0; 32768];
        let mut is_empty = true;
        while !self.done.load(Ordering::Acquire) {
            match body.read(&mut buf) {
                Ok(0) => return !is_empty,
                Ok(_) => is_empty = false,
                Err(_) => return false,
            }
        }
        false
    }

    /// The answer for a part. If the server lets it wait too long, another copy begins there.
    fn after_a_jump(
        &self,
        get: &Arc<Get>,
        path: &str,
        range: Option<&str>,
        jump: Option<Jump>,
    ) -> Answer {
        let Some((anew, jump)) = self.anew.as_ref().zip(jump) else {
            return Answer::Came(self.call(get, path, range));
        };
        let (answer, answered) = mpsc::channel();
        let asks = Arc::clone(get);
        let (wanted, bytes) = (path.to_owned(), range.map(str::to_owned));
        let asked = thread::Builder::new()
            .name("tv-hls-jump".into())
            .spawn(move || {
                let _ = answer.send(asks(&wanted, bytes.as_deref()));
            });
        if asked.is_err() {
            return Answer::Came(self.call(get, path, range));
        }
        let response = loop {
            match answered.recv_timeout(jump.patience) {
                Ok(response) => break response,
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Failure::Unavailable),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            {
                let mut asking = self.asking.lock().unwrap();
                if asking.restarts != jump.restarts {
                    return Answer::Ended;
                }
                let is_open = !self.done.load(Ordering::Acquire);
                // It has only waited in line, while the one before is asked for again.
                if is_open && asking.follows(jump.part, jump.far) {
                    continue;
                }
                if is_open
                    && asking.wants(jump.part)
                    && asking.patience(jump.part, jump.far).is_some()
                {
                    let target = asking.paths[&jump.part].clone();
                    let earlier = asking
                        .open
                        .iter()
                        .copied()
                        .filter(|part| {
                            *part < jump.part && asking.wants(*part) && !asking.came.contains(part)
                        })
                        .min()
                        .and_then(|part| asking.paths.get(&part).map(|path| (part, path.clone())));
                    let (first, begins) =
                        earlier
                            .as_ref()
                            .map_or((jump.part, jump.begins), |(part, path)| {
                                let begins = self
                                    .parts()
                                    .and_then(|parts| parts.before(path))
                                    .as_deref()
                                    .and_then(tv_parts::number)
                                    .unwrap_or(*part);
                                (*part, begins.min(jump.begins))
                            });
                    let (first, begins, earlier) = if self
                        .parts()
                        .and_then(|parts| parts.copy_limit(begins))
                        .is_some_and(|limit| jump.part >= limit)
                    {
                        (jump.part, jump.begins, None)
                    } else {
                        (first, begins, earlier)
                    };
                    self.begin(&mut asking, anew, first, begins);
                    let mut attempt =
                        self.in_line(&mut asking, jump.part, begins, jump.far, &target);
                    // Without an index, the earlier request itself supplies the correct runtimeTicks.
                    if let Some((_, path)) = earlier
                        && attempt.way.is_empty()
                    {
                        attempt.way.push(path);
                    }
                    return Answer::Anew(attempt);
                }
            }
            break answered.recv().unwrap_or(Err(Failure::Unavailable));
        };
        if self.done.load(Ordering::Acquire) {
            (self.stop)();
            return Answer::Came(Err(Failure::Unavailable));
        }
        Answer::Came(response)
    }

    /// Mark the session closed and wake all waiters (used on Drop and listener exit).
    fn shutdown(&self) {
        self.done.store(true, Ordering::Release);
        {
            let _guard = self.prime.lock().unwrap();
            self.prime_cv.notify_all();
        }
        {
            let _guard = self.first.lock().unwrap();
            self.first_cv.notify_all();
        }
    }

    /// Clear the initial Pending master slot if spawning the primer thread failed.
    fn cancel_primed_master(&self, master_name: &str) {
        let mut prime = self.prime.lock().unwrap();
        if matches!(prime.playlists.get(master_name), Some(Slot::Pending)) {
            prime.playlists.remove(master_name);
        }
        self.prime_cv.notify_all();
    }

    /// Call upstream only while the proxy is alive. If `Proxy::drop` happens during the
    /// request, invoke `stop()` again so any server transcode started late is cleaned up.
    fn call_upstream(
        &self,
        path: &str,
        range: Option<&str>,
    ) -> Result<Response<ureq::Body>, Failure> {
        self.call(&self.get(), path, range)
    }

    fn call(
        &self,
        get: &Arc<Get>,
        path: &str,
        range: Option<&str>,
    ) -> Result<Response<ureq::Body>, Failure> {
        if self.done.load(Ordering::Acquire) {
            return Err(Failure::Unavailable);
        }
        let res = get(path, range);
        if self.done.load(Ordering::Acquire) {
            (self.stop)();
            return Err(Failure::Unavailable);
        }
        res
    }

    fn fetch_playlist(&self, name: &str, path: &str) -> Result<String, ()> {
        let Ok(response) = self.fetch(name, path, None) else {
            return Err(());
        };
        if response.status().as_u16() != 200 {
            return Err(());
        }
        let mut body = manifest(response).ok().flatten().ok_or(())?;
        if !name.ends_with("/master.m3u8") {
            match &self.cuts {
                Cuts::Here(parts) => body = parts.list(&body).unwrap_or(body),
                Cuts::Listed => {
                    if tv_parts::made_up(&body) && path.contains(tv_parts::LENGTH) {
                        let longer = path.replace(tv_parts::LENGTH, tv_parts::LONG);
                        let response = self.call_upstream(&longer, None).map_err(|_| ())?;
                        if response.status().as_u16() != 200 {
                            return Err(());
                        }
                        body = manifest(response).ok().flatten().ok_or(())?;
                    }
                    if let Some(parts) = Parts::listed(&body) {
                        let _ = self.listed.set(parts);
                    }
                }
                Cuts::Unknown => (),
            }
        }
        let is_master = name.ends_with("/master.m3u8");
        let mut routes = self.routes.lock().unwrap();
        let Ok(mut data) = routes.rewrite(&body, is_master) else {
            return Err(());
        };
        if self.start > 0.0 {
            if is_master {
                // AVPlayer opens there. Seeking after it has opened makes the server
                // begin twice.
                let line = format!(
                    "#EXTM3U\n#EXT-X-START:TIME-OFFSET={:.3},PRECISE=YES",
                    self.start
                );
                data = data.replacen("#EXTM3U", &line, 1);
            } else if data.contains("#EXT-X-MAP:")
                && let Some((seg_name, seg_path)) = routes.first_read(&data, self.start)
            {
                let mut first = self.first.lock().unwrap();
                if matches!(*first, First::Unknown) {
                    *first = First::Listed(seg_name, seg_path);
                }
            }
        }
        Ok(data)
    }

    /// Prime master, single-variant playlist, and the first segment + init header in the
    /// background right when `Proxy::start` runs, overlapping server latency with AVPlayer init.
    /// Every next stage is reserved as `Pending`/`InFlight` before publishing the previous `Ready`
    /// so AVPlayer cannot race in between and trigger a duplicate upstream request.
    fn prime(&self, master_name: String, master_path: String) {
        if self.done.load(Ordering::Acquire) {
            let mut prime = self.prime.lock().unwrap();
            prime.playlists.remove(&master_name);
            self.prime_cv.notify_all();
            return;
        }
        let master = self.fetch_playlist(&master_name, &master_path);
        let next_main = master.as_ref().ok().and_then(|master_data| {
            if self.done.load(Ordering::Acquire) {
                return None;
            }
            let variants: Vec<&str> = master_data
                .lines()
                .filter(|l| !l.starts_with('#') && l.ends_with(".m3u8"))
                .collect();
            if variants.len() != 1 {
                return None;
            }
            let main_name = variants[0].to_owned();
            let main_path = self.routes.lock().unwrap().paths.get(&main_name).cloned()?;
            Some((main_name, main_path))
        });
        {
            let mut prime = self.prime.lock().unwrap();
            if let Some((ref main_name, _)) = next_main {
                prime.playlists.insert(main_name.clone(), Slot::Pending);
            }
            match master {
                Ok(data) => {
                    prime.playlists.insert(master_name, Slot::Ready(data));
                }
                Err(()) => {
                    prime.playlists.remove(&master_name);
                }
            }
            self.prime_cv.notify_all();
        }
        let Some((main_name, main_path)) = next_main else {
            return;
        };
        if self.done.load(Ordering::Acquire) {
            let mut prime = self.prime.lock().unwrap();
            prime.playlists.remove(&main_name);
            self.prime_cv.notify_all();
            return;
        }
        let main = self.fetch_playlist(&main_name, &main_path);
        let (init_pair, seg_pair) = match &main {
            Ok(main_data) if !self.done.load(Ordering::Acquire) => {
                let routes = self.routes.lock().unwrap();
                let init_pair = main_data
                    .lines()
                    .find_map(|l| l.strip_prefix("#EXT-X-MAP:"))
                    .and_then(|rest| rest.split_once("URI=\""))
                    .and_then(|(_, after)| after.split_once('"'))
                    .map(|(uri, _)| uri)
                    .and_then(|name| {
                        routes
                            .paths
                            .get(name)
                            .map(|path| (name.to_owned(), path.clone()))
                    });
                let seg_pair = if self.start > 0.0 {
                    routes.first_read(main_data, self.start)
                } else {
                    main_data
                        .lines()
                        .find(|l| !l.starts_with('#') && !l.is_empty())
                        .and_then(|name| {
                            routes
                                .paths
                                .get(name)
                                .map(|path| (name.to_owned(), path.clone()))
                        })
                };
                (init_pair, seg_pair)
            }
            _ => (None, None),
        };
        let mut prime_media = false;
        {
            // Lock order: `first` before `prime` (matches Drop and avoids deadlock).
            let mut first = self.first.lock().unwrap();
            let mut prime = self.prime.lock().unwrap();
            if self.start > 0.0 {
                if let (Some((init_name, _)), Some((seg_name, _))) = (&init_pair, &seg_pair)
                    && matches!(*first, First::Unknown | First::Listed(..))
                {
                    *first = First::InFlight(seg_name.clone());
                    prime.init.insert(init_name.clone(), Slot::Pending);
                    prime_media = true;
                }
            } else {
                if let Some((init_name, _)) = &init_pair {
                    prime.init.insert(init_name.clone(), Slot::Pending);
                    prime_media = true;
                }
                if let Some((seg_name, _)) = &seg_pair
                    && matches!(*first, First::Unknown)
                {
                    *first = First::InFlight(seg_name.clone());
                    prime_media = true;
                }
            }
            match main {
                Ok(data) => {
                    prime.playlists.insert(main_name, Slot::Ready(data));
                }
                Err(()) => {
                    prime.playlists.remove(&main_name);
                }
            }
            self.prime_cv.notify_all();
        }
        if !prime_media {
            return;
        }
        if self.start > 0.0 {
            // Resume: request target segment FIRST so Jellyfin starts ffmpeg once at the resume
            // point and writes both -1.mp4 and the target segment; then read -1.mp4.
            if let (Some((init_name, init_path)), Some((seg_name, seg_path))) =
                (init_pair, seg_pair)
            {
                let asked = Instant::now();
                let seg_res = self.read(&seg_path, None);
                self.times
                    .lock()
                    .unwrap()
                    .segment
                    .get_or_insert(millis(asked));
                let seg_ok = match seg_res {
                    Ok(resp) if resp.status().as_u16() == 200 => {
                        let mut first = self.first.lock().unwrap();
                        *first = First::Waiting(seg_name, resp);
                        self.first_cv.notify_all();
                        true
                    }
                    _ => {
                        let mut first = self.first.lock().unwrap();
                        *first = First::Spent;
                        self.first_cv.notify_all();
                        false
                    }
                };
                if !seg_ok || self.done.load(Ordering::Acquire) {
                    let mut prime = self.prime.lock().unwrap();
                    if !seg_ok && !self.done.load(Ordering::Acquire) {
                        prime.init.insert(init_name, Slot::Failed);
                    } else {
                        prime.init.remove(&init_name);
                    }
                    self.prime_cv.notify_all();
                    return;
                }
                let asked = Instant::now();
                let init_bytes = self.call_upstream(&init_path, None).ok().and_then(|resp| {
                    self.times.lock().unwrap().init.get_or_insert(millis(asked));
                    if resp.status().as_u16() != 200 {
                        return None;
                    }
                    let mut bytes = Vec::new();
                    resp.into_body()
                        .into_reader()
                        .take(MAX_MANIFEST + 1)
                        .read_to_end(&mut bytes)
                        .ok()?;
                    (bytes.len() as u64 <= MAX_MANIFEST).then_some(bytes)
                });
                let mut prime = self.prime.lock().unwrap();
                match init_bytes {
                    Some(bytes) => {
                        prime.init.insert(init_name, Slot::Ready(bytes));
                    }
                    None if !self.done.load(Ordering::Acquire) => {
                        prime.init.insert(init_name, Slot::Failed);
                    }
                    None => {
                        prime.init.remove(&init_name);
                    }
                }
                self.prime_cv.notify_all();
            }
        } else {
            // Start from 0:00: fetch init header (starts ffmpeg at 0:00), then first segment.
            let mut init_ok = true;
            if let Some((init_name, init_path)) = init_pair {
                let asked = Instant::now();
                let init_bytes = self.call_upstream(&init_path, None).ok().and_then(|resp| {
                    self.times.lock().unwrap().init.get_or_insert(millis(asked));
                    if resp.status().as_u16() != 200 {
                        return None;
                    }
                    let mut bytes = Vec::new();
                    resp.into_body()
                        .into_reader()
                        .take(MAX_MANIFEST + 1)
                        .read_to_end(&mut bytes)
                        .ok()?;
                    (bytes.len() as u64 <= MAX_MANIFEST).then_some(bytes)
                });
                {
                    let mut prime = self.prime.lock().unwrap();
                    match init_bytes {
                        Some(bytes) => {
                            prime.init.insert(init_name, Slot::Ready(bytes));
                        }
                        None => {
                            init_ok = false;
                            if !self.done.load(Ordering::Acquire) {
                                prime.init.insert(init_name, Slot::Failed);
                            } else {
                                prime.init.remove(&init_name);
                            }
                        }
                    }
                    self.prime_cv.notify_all();
                }
            }
            if let Some((seg_name, seg_path)) = seg_pair {
                if !init_ok || self.done.load(Ordering::Acquire) {
                    let mut first = self.first.lock().unwrap();
                    if matches!(&*first, First::InFlight(w) if w == &seg_name) {
                        *first = First::Spent;
                        self.first_cv.notify_all();
                    }
                    return;
                }
                let asked = Instant::now();
                let seg_res = self.read(&seg_path, None);
                self.times
                    .lock()
                    .unwrap()
                    .segment
                    .get_or_insert(millis(asked));
                let mut first = self.first.lock().unwrap();
                *first = match seg_res {
                    Ok(resp) if resp.status().as_u16() == 200 => First::Waiting(seg_name, resp),
                    _ => First::Spent,
                };
                self.first_cv.notify_all();
            }
        }
    }

    fn take_primed_playlist(&self, name: &str) -> Option<String> {
        let mut prime = self.prime.lock().unwrap();
        loop {
            match prime.playlists.get(name) {
                Some(Slot::Pending) if !self.done.load(Ordering::Acquire) => {
                    prime = self.prime_cv.wait(prime).unwrap();
                }
                Some(Slot::Ready(data)) => return Some(data.clone()),
                _ => return None,
            }
        }
    }

    fn take_primed_init(&self, name: &str) -> Option<Result<Vec<u8>, ()>> {
        let mut prime = self.prime.lock().unwrap();
        loop {
            match prime.init.get(name) {
                Some(Slot::Pending) if !self.done.load(Ordering::Acquire) => {
                    prime = self.prime_cv.wait(prime).unwrap();
                }
                Some(Slot::Ready(bytes)) => return Some(Ok(bytes.clone())),
                Some(Slot::Failed) => {
                    prime.init.remove(name);
                    return Some(Err(()));
                }
                _ => return None,
            }
        }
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
            // the segment that is wanted. Wait for an in-flight resume segment or ask for it
            // without holding the mutex across network I/O so `Proxy::drop` never blocks.
            let listed = {
                let mut first = self.first.lock().unwrap();
                while matches!(&*first, First::InFlight(_)) && !self.done.load(Ordering::Acquire) {
                    first = self.first_cv.wait(first).unwrap();
                }
                if let First::Listed(..) = &*first
                    && let First::Listed(seg_name, seg_path) =
                        std::mem::replace(&mut *first, First::Spent)
                {
                    *first = First::InFlight(seg_name.clone());
                    Some((seg_name, seg_path))
                } else {
                    None
                }
            };
            if let Some((seg_name, seg_path)) = listed {
                let res = self.read(&seg_path, None);
                let mut first = self.first.lock().unwrap();
                *first = match res {
                    Ok(response) => {
                        self.times.lock().unwrap().segment = Some(millis(asked));
                        First::Waiting(seg_name, response)
                    }
                    Err(_) => First::Spent,
                };
                self.first_cv.notify_all();
            }
        } else if range.is_none() {
            let mut first = self.first.lock().unwrap();
            while matches!(&*first, First::InFlight(waiting) if waiting == name)
                && !self.done.load(Ordering::Acquire)
            {
                first = self.first_cv.wait(first).unwrap();
            }
            if self.done.load(Ordering::Acquire) {
                return Err(Failure::Unavailable);
            }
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
            let reading = self.get();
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
        if playlist {
            let data = match self.take_primed_playlist(name) {
                Some(data) => data,
                None => {
                    if self.done.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    match self.fetch_playlist(name, &path) {
                        Ok(data) => data,
                        Err(()) => return reject(&mut stream, "502 Bad Gateway"),
                    }
                }
            };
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
        let range = range.as_deref();
        if range.is_none()
            && path.contains("/hls1/main/-1.")
            && let Some(primed) = self.take_primed_init(name)
        {
            let Ok(bytes) = primed else {
                return reject(&mut stream, "502 Bad Gateway");
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                bytes.len()
            )?;
            if !head {
                stream.write_all(&bytes)?;
            }
            return Ok(());
        }
        if self.done.load(Ordering::Acquire) {
            return Ok(());
        }
        let Ok(response) = self.fetch(name, &path, range) else {
            return reject(&mut stream, "502 Bad Gateway");
        };
        match response.status().as_u16() {
            200 => (),
            206 if range.is_some() => (),
            416 => return reject(&mut stream, "416 Range Not Satisfiable"),
            _ => return reject(&mut stream, "502 Bad Gateway"),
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
    use std::sync::atomic::AtomicUsize;

    const ORIGIN: &str = "https://media.example.test/sub";

    /// Nothing takes this long unless it never comes. A busy machine can stand still for seconds.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// Waits for a state, however long the machine takes to get there.
    fn until(what: &str, is_so: impl Fn() -> bool) {
        let since = Instant::now();
        while !is_so() {
            assert!(since.elapsed() < PATIENCE, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn load(url: &Uri, target: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect(url.authority().unwrap().as_str()).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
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
        // Wait for primer's 0.mp4 call before issuing the explicit Range request so the log order is deterministic.
        until("it has come so far", || calls.lock().unwrap().len() >= 4);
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
        assert_eq!(
            *get,
            [
                (
                    format!("/Videos/{}/master.m3u8?VideoCodec=h264", id.simple()),
                    None,
                ),
                (format!("/Videos/{id}/main.m3u8?PlaySessionId=abc"), None),
                (format!("/Videos/{id}/hls1/main/-1.mp4"), None),
                (format!("/Videos/{id}/hls1/main/0.mp4"), None),
                (
                    format!("/Videos/{id}/hls1/main/0.mp4"),
                    Some("bytes=2-3".to_owned()),
                ),
            ]
        );
        drop(proxy);
        stopped.recv_timeout(PATIENCE).unwrap();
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
        let sent_paths: Vec<_> = received.try_iter().collect();
        assert_eq!(sent_paths[0], format!("/Videos/{id}/master.m3u8"));
        assert_eq!(
            sent_paths[1],
            format!("/Videos/{id}/main.m3u8?MediaSourceId=film")
        );
        assert!(
            !sent_paths.iter().any(|p| p.contains("Trickplay")),
            "{sent_paths:?}"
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
        assert!(
            !asked
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains("/Subtitles/")),
            "nobody chose a track yet"
        );
        let part = |list: &str, at: usize| {
            let list = load(&url, list, "User-Agent: player\r\n");
            assert!(list.starts_with("HTTP/1.1 200"), "{list}");
            let part = list.lines().filter(|l| l.ends_with(".vtt")).nth(at);
            load(&url, part.unwrap(), "")
        };
        assert!(!part(&lists[0], 0).contains("Привет"));
        until("it has come so far", || !proxy.subtitles().loading);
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
            anew: None,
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
                anew: None,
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
        // The header and the first part are asked for ahead of the player.
        let header = list.split('"').nth(1).unwrap();
        assert_eq!(get(&format!("{origin}{header}")), "init");
        assert_eq!(get(&format!("{origin}{}", paths[0])), "part");
        // Not again once the copy has been there.
        for (part, expected) in [(2, vec!["1", "2"]), (1, vec!["1"]), (3, vec!["3"])] {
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
                anew: None,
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
        // The header and the first part are asked for ahead of the player.
        let header = list.split('"').nth(1).unwrap();
        get(&format!("{origin}{header}")).unwrap();
        let first = list.lines().find(|line| line.starts_with('/')).unwrap();
        get(&format!("{origin}{first}")).unwrap();
        asked.lock().unwrap().clear();
        std::thread::scope(|scope| {
            let player = scope.spawn(|| get(&part));
            at_earlier.recv().unwrap();
            drop(proxy);
            go_on.send(()).unwrap();
            assert!(player.join().unwrap().is_err());
        });
        assert_eq!(*asked.lock().unwrap(), ["1"]);
    }

    /// A server that copies slowly, as Jellyfin does it. Every body names the second that is really in
    /// it, by the way ffmpeg counts from where it began.
    struct Copying {
        _proxy: Proxy,
        url: Uri,
        keys: Vec<f64>,
        parts: Vec<String>,
        log: Asked,
        /// So many of the next parts fail, before anything has begun.
        fails: Arc<AtomicUsize>,
        odd: Arc<Mutex<Odd>>,
    }

    /// What happens once.
    #[derive(Default)]
    struct Odd {
        /// This part takes so long.
        slow: Option<(usize, Duration)>,
        /// This one fails, before anything has begun.
        fails: Option<usize>,
    }

    impl Copying {
        /// The first copy comes no further than the part `reach` while anybody waits, and its first
        /// part takes `slow`.
        fn start(keys: Vec<f64>, start: f64, reach: usize, slow: Duration) -> Self {
            #[derive(Default)]
            struct Copy {
                count: usize,
                began: Option<usize>,
                /// The parts that this play session has a file of, and where the copy began that
                /// wrote it.
                files: HashMap<usize, usize>,
                /// The last one that was written.
                newest: usize,
            }
            let id = Uuid::new_v4();
            let log = Asked::default();
            let (seen, begun) = (Arc::clone(&log), Arc::clone(&log));
            let copies = Arc::new((Mutex::new(Copy::default()), Condvar::new()));
            // The turns of each play session.
            let turns = Mutex::new(HashMap::<usize, Arc<Mutex<()>>>::new());
            let wakes = Arc::clone(&copies);
            let film_keys = keys.clone();
            let duration = keys.last().copied().unwrap_or_default().max(195.0) + 5.0;
            let parts = Parts::of(keys.clone(), duration).unwrap();
            let starts: Vec<_> = parts
                .list(film("main.m3u8"))
                .unwrap()
                .lines()
                .filter_map(|line| {
                    line.split_once("runtimeTicks=")
                        .filter(|_| tv_parts::number(line).is_some())
                })
                .map(|(_, ticks)| ticks.split('&').next().unwrap().parse::<u64>().unwrap())
                .map(|ticks| {
                    keys.iter()
                        .position(|key| (*key * 1e7).round() as u64 == ticks)
                        .unwrap()
                })
                .collect();
            let fails = Arc::new(AtomicUsize::new(0));
            let failing = Arc::clone(&fails);
            let odd = Arc::new(Mutex::new(Odd::default()));
            let once = Arc::clone(&odd);
            // What the play session `session` answers.
            let serve = Arc::new(
                move |session: usize, path: &str| -> Result<Response<ureq::Body>, Failure> {
                    let data = |text: String| Response::new(ureq::Body::builder().data(text));
                    let Some(part) = tv_parts::number(path) else {
                        return Ok(data(film(path).to_owned()));
                    };
                    // It has ended, and nothing more is sent there.
                    if copies.0.lock().unwrap().count != session {
                        return Err(Failure::Unavailable);
                    }
                    seen.lock().unwrap().push(part.to_string());
                    let delay = once.lock().unwrap().slow.take_if(|it| it.0 == part);
                    thread::sleep(delay.map_or(Duration::ZERO, |it| it.1));
                    if once
                        .lock()
                        .unwrap()
                        .fails
                        .take_if(|it| *it == part)
                        .is_some()
                    {
                        return Err(Failure::Unavailable);
                    }
                    let one_less = |left: usize| left.checked_sub(1);
                    let (set, get) = (Ordering::AcqRel, Ordering::Acquire);
                    if failing.fetch_update(set, get, one_less).is_ok() {
                        thread::sleep(Duration::from_millis(200));
                        return Err(Failure::Unavailable);
                    }
                    let turn = Arc::clone(turns.lock().unwrap().entry(session).or_default());
                    let _turn = turn.lock().unwrap();
                    let mut copy = copies.0.lock().unwrap();
                    if copy.count != session {
                        return Err(Failure::Unavailable);
                    }
                    let is_first = copy.began.is_none();
                    let real = |began: usize| {
                        let real = tv_parts::cuts(&film_keys, starts[began]);
                        data(format!("at {}", real[part - began]))
                    };
                    // What is there is given out, and the copy that runs goes on.
                    if let Some(began) = copy.files.get(&part) {
                        return Ok(real(*began));
                    }
                    let goes_on = part <= copy.newest + 24;
                    let ahead = copy.began.filter(|began| *began <= part && goes_on);
                    let began = ahead.unwrap_or(part);
                    // The file of the next one is there: of the copy before.
                    let is_half = ahead.is_none() && copy.files.contains_key(&(part + 1));
                    copy.began = Some(began);
                    let before = ahead.map_or(part, |_| copy.newest);
                    let is_slow = copy.count == 0;
                    let written =
                        (before.min(part)..=part + 1).filter(|at| !is_slow || *at <= reach);
                    copy.files.extend(written.map(|at| (at, began)));
                    copy.newest = before.max(part + 1);
                    let count = copy.count;
                    let ended = |time| {
                        let copy = copies.0.lock().unwrap();
                        let wait = copies
                            .1
                            .wait_timeout_while(copy, time, |c| c.count == count);
                        wait.unwrap().0.count != count
                    };
                    drop(copy);
                    if count == 0 && part > reach {
                        if ended(Duration::from_secs(5)) {
                            return Ok(data("at half of it".to_owned()));
                        }
                        return Err(Failure::Unavailable);
                    }
                    if count == 0 && is_first && ended(slow) {
                        return Err(Failure::Unavailable);
                    }
                    if is_half {
                        return Ok(data("at half of it".to_owned()));
                    }
                    Ok(real(began))
                },
            );
            let first = Arc::clone(&serve);
            let proxy = Proxy::start(
                ORIGIN,
                id,
                &format!("/Videos/{id}/master.m3u8"),
                Opening {
                    start,
                    cuts: Cuts::Here(parts),
                    anew: Some(Box::new(move || {
                        begun.lock().unwrap().push("anew".to_owned());
                        let mut copy = wakes.0.lock().unwrap();
                        (copy.count, copy.began) = (copy.count + 1, None);
                        copy.files.clear();
                        wakes.1.notify_all();
                        let (serve, session) = (Arc::clone(&serve), copy.count);
                        (
                            Arc::new(move |path: &str, _: Option<&str>| serve(session, path)),
                            None,
                        )
                    })),
                },
                Subtitles::default(),
                move |path, _| first(0, path),
                || (),
            )
            .unwrap();
            let url = proxy.url().parse::<Uri>().unwrap();
            let master = load(&url, url.path(), "");
            let list = load(&url, master.lines().last().unwrap(), "");
            let header = list.split('"').nth(1).unwrap();
            assert!(load(&url, header, "").ends_with("init"));
            let parts = list.lines().filter(|line| line.starts_with('/'));
            Self {
                parts: parts.map(str::to_owned).collect(),
                _proxy: proxy,
                url,
                keys,
                log,
                fails,
                odd,
            }
        }

        /// Whether the part has come, with the picture that the list promises.
        fn plays(&self, part: usize) -> bool {
            let reply = load(&self.url, &self.parts[part], "");
            let real = reply.split_once("\r\n\r\nat ").map(|(_, at)| at);
            if let Some(real) = real {
                assert_eq!(real, self.keys[part].to_string(), "part {part}");
            }
            real.is_some()
        }

        /// The player is at `from` and jumps to each of `to` in turn. Whether the last one comes.
        fn jumps(&self, from: usize, to: &[usize]) -> bool {
            for part in 0..=from {
                assert!(self.plays(part));
            }
            self.log.lock().unwrap().clear();
            thread::scope(|scope| {
                let mut last = None;
                for part in to {
                    last = Some(scope.spawn(|| self.plays(*part)));
                    self.has_in_line(*part);
                    self.is_asked();
                }
                last.unwrap().join().unwrap()
            })
        }

        /// Waits until the server is asked for something.
        fn is_asked(&self) {
            until("the server is asked", || {
                !self.log.lock().unwrap().is_empty()
            });
        }

        /// Waits until the player's request for `part` has its place in line. A thread can take
        /// longer to begin than any time that a test would wait.
        fn has_in_line(&self, part: usize) {
            let asking = &self._proxy.session.asking;
            until("a part is in line", || {
                asking.lock().unwrap().open.contains(&part)
            });
        }

        /// What the server was asked for since.
        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.lock().unwrap())
        }
    }

    /// A key frame each 5 s.
    fn even_keys() -> Vec<f64> {
        (0..40).map(|part| f64::from(part) * 5.0).collect()
    }

    /// And two that are close, at 60 s and 60.4 s: ffmpeg begun at the first one, part 12, would
    /// pass over the other.
    fn close_keys() -> Vec<f64> {
        let mut keys = even_keys();
        keys.insert(13, 60.4);
        keys
    }

    /// The viewer does not wait for a server that is slow, and the app knows when it may sleep.
    #[test]
    fn a_closed_film_tells_when_the_server_has_ended_it() {
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let id = Uuid::new_v4();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            |path, _| Ok(Response::new(ureq::Body::builder().data(film(path)))),
            move || {
                let _ = released.lock().unwrap().recv_timeout(PATIENCE);
            },
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        assert!(load(&url, url.path(), "").contains("#EXTM3U"));
        proxy.end();
        assert!(!proxy.is_over(), "the server has not ended it yet");
        release.send(()).unwrap();
        until("the server has ended it", || proxy.is_over());
    }

    /// The server would let a part within 24 of the last one wait for the copy that runs.
    #[test]
    fn a_part_that_waits_after_a_jump_makes_the_server_begin_there() {
        let film = Copying::start(close_keys(), 0.0, 4, Duration::ZERO);
        for part in 0..3 {
            assert!(film.plays(part));
        }
        assert_eq!(film.asked(), ["0", "1", "2"], "no jump");
        // The copy begins at the part before.
        assert!(film.plays(12));
        assert_eq!(film.asked(), ["11", "anew", "11", "12"]);
        assert!(film.plays(13) && film.plays(18));
        assert_eq!(film.asked(), ["13", "18"], "what is there begins nothing");
    }

    /// Where the server begins another copy by itself, that one gets the time for its first part.
    #[test]
    fn a_far_jump_waits_longer_than_a_near_one() {
        let equal = far("/hls1/main/7.mp4?SegmentLength=6&a=1");
        let by_key_frame = far("/hls1/main/7.mp4?SegmentLength=1&a=1");
        for (copy, part, far, waits) in [
            (None, 30, by_key_frame, None),
            (Some(0), 2, by_key_frame, None),
            (Some(9), 3, by_key_frame, None),
            (Some(0), 3, by_key_frame, Some(600)),
            (Some(10), 34, by_key_frame, Some(600)),
            (Some(10), 35, by_key_frame, Some(1500)),
            (Some(10), 14, equal, Some(600)),
            (Some(10), 15, equal, Some(1500)),
        ] {
            let asking = Asking {
                copy,
                ..Asking::default()
            };
            let waits = waits.map(Duration::from_millis);
            assert_eq!(asking.patience(part, far), waits, "{copy:?} to {part}");
        }
    }

    /// A finger on the timeline asks for one place after another.
    #[test]
    fn of_many_jumps_only_the_last_one_begins_a_copy() {
        let film = Copying::start(even_keys(), 0.0, 1, Duration::ZERO);
        assert!(film.jumps(0, &[5, 9, 13]));
        assert_eq!(film.asked(), ["5", "anew", "13"]);
    }

    /// Ten seconds ahead, pressed again and again, is one part or two each time.
    #[test]
    fn many_short_steps_are_a_jump() {
        for step in [1, 2] {
            let film = Copying::start(even_keys(), 0.0, 6, Duration::ZERO);
            let steps: Vec<_> = (1..=10).map(|press| 6 + press * step).collect();
            let last = 6 + 10 * step;
            assert!(film.jumps(6, &steps), "steps of {step}");
            let asked = film.asked();
            assert_eq!(asked.iter().filter(|part| *part == "anew").count(), 1);
            assert!(asked.contains(&last.to_string()));
        }
    }

    fn nearly_one_second_keys() -> Vec<f64> {
        // The short spacing introduces an extra cut on a copy started far enough back.
        let mut keys: Vec<_> = (0..1200).map(|frame| f64::from(frame) * 1.001).collect();
        keys.insert(1051, 1050.0 * 1.001 + 0.4);
        keys
    }

    #[test]
    fn a_far_seek_on_a_slow_copy_starts_close_to_the_wanted_time() {
        let keys = nearly_one_second_keys();
        let film = Copying::start(keys, 0.0, 0, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        // Index 599 starts at 599.599 s in both playlists.
        let part = &film.parts[599];
        let reply = load(&film.url, part, "");
        assert!(
            reply.ends_with(&format!("at {}", film.keys[599])),
            "{reply}"
        );
        let asked = film.asked();
        let restart = asked.iter().position(|part| part == "anew").unwrap();
        assert_eq!(&asked[restart + 1..], ["599"]);
    }

    #[test]
    fn playback_rotates_before_the_first_segment_with_a_wrong_end() {
        let keys = nearly_one_second_keys();
        let film = Copying::start(keys, 0.0, usize::MAX, Duration::ZERO);
        let session = &film._proxy.session;
        for part in 0..=1052 {
            let path = session.routes.lock().unwrap().paths[&film.parts[part]].clone();
            let mut response = session.read(&path, None).unwrap();
            let key = film.keys[part + usize::from(part > 1050)];
            assert_eq!(
                response.body_mut().read_to_string().unwrap(),
                format!("at {key}")
            );
        }
        let asked = film.asked();
        let boundary = ["1049", "anew", "1050", "1051", "1052"].map(str::to_owned);
        assert!(
            asked.ends_with(&boundary),
            "{:?}",
            &asked[asked.len().saturating_sub(8)..]
        );
        assert_eq!(asked.iter().filter(|part| *part == "anew").count(), 1);
    }

    #[test]
    fn a_later_timeout_does_not_start_a_second_copy_for_the_part_still_wanted() {
        let film = Copying::start(even_keys(), 0.0, 0, Duration::ZERO);
        assert!(film.plays(0));
        let session = &film._proxy.session;
        // Requests arrive out of order, and 9's timer expires first.
        let later = session.first_attempt(9, 9, 24, "/hls1/main/9.mp4").unwrap();
        let _earlier = session.first_attempt(8, 8, 24, "/hls1/main/8.mp4").unwrap();
        let _latest = session
            .first_attempt(10, 10, 24, "/hls1/main/10.mp4")
            .unwrap();
        let answer = session.after_a_jump(
            &later.get,
            "/hls1/main/9.mp4",
            None,
            Some(Jump {
                part: 9,
                begins: 9,
                far: 24,
                restarts: later.restarts,
                patience: Duration::ZERO,
            }),
        );
        let Answer::Anew(new) = answer else {
            panic!("the stalled copy should be replaced");
        };
        let earlier = session.attempt(8, 8, 24, "/hls1/main/8.mp4").unwrap();
        assert_eq!(earlier.restarts, later.restarts + 1);
        assert_eq!(new.way.len(), 1);
        assert_eq!(tv_parts::number(&new.way[0]), Some(8));
        assert!((new.get)(&new.way[0], None).is_ok());
        assert!((new.get)("/hls1/main/9.mp4", None).is_ok());
        drop(new);
        assert!((earlier.get)("/hls1/main/8.mp4", None).is_ok());
        assert_eq!(
            film.asked().iter().filter(|part| *part == "anew").count(),
            1
        );
    }

    #[test]
    fn a_jump_too_far_and_a_little_back_begins_a_copy_there() {
        let film = Copying::start(even_keys(), 0.0, 10, Duration::ZERO);
        assert!(film.jumps(10, &[30, 25]));
        assert_eq!(film.asked(), ["30", "anew", "25"]);
    }

    /// The server went back in the same session, where the next part was left by the copy before. It
    /// gave out what ffmpeg had just begun to write, and the film went on four seconds too far.
    #[test]
    fn a_part_behind_the_beginning_of_a_copy_is_whole() {
        let film = Copying::start(even_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.jumps(2, &[24]));
        assert_eq!(film.asked(), ["24", "anew", "24"]);
        assert!(film.plays(23));
        assert_eq!(film.asked(), ["anew", "23"]);
        assert!(film.plays(24) && film.plays(25) && film.plays(23));
        assert_eq!(film.asked(), ["24", "25", "23"], "what has come is there");
        assert!(film.plays(10) && film.plays(9) && film.plays(10));
        assert_eq!(film.asked(), ["anew", "10", "anew", "9", "10"]);
    }

    /// The part is there, but the server is busy with the one that the player jumped to before.
    #[test]
    fn a_jump_back_does_not_wait_for_the_part_that_it_left() {
        for (to, back) in [(20, 1), (20, 3), (5, 3), (5, 4)] {
            let film = Copying::start(even_keys(), 0.0, 4, Duration::ZERO);
            for part in 0..3 {
                assert!(film.plays(part));
            }
            film.asked();
            let since = Instant::now();
            thread::scope(|scope| {
                scope.spawn(|| film.plays(to));
                film.has_in_line(to);
                film.is_asked();
                assert!(film.plays(back));
                assert!(since.elapsed() < Duration::from_secs(3), "{to} to {back}");
            });
            // One that is near it is asked for again, but not before it.
            let mut asked = format!("{to} anew {back}");
            if to <= back + 2 {
                asked = format!("{asked} {to}");
            }
            assert_eq!(film.asked().join(" "), asked);
        }
    }

    /// The server begins there by itself, among the files that it has: those are all before it.
    #[test]
    fn what_lies_between_two_copies_of_a_session_is_behind() {
        let mut asking = Asking::default();
        for part in 0..3 {
            asking.ask(part, part, 24);
            assert!(!asking.is_behind(part, part));
            asking.copy = Some(part);
            asking.came.insert(part);
        }
        asking.ask(27, 26, 24);
        assert!(!asking.is_behind(27, 26) && !asking.is_behind(28, 28));
        assert!(asking.is_behind(25, 25) && asking.is_behind(3, 3));
        assert!(!asking.is_behind(2, 2));
        asking.begin(25, 25);
        assert!(!asking.is_behind(25, 25) && asking.is_behind(2, 2));
    }

    /// The player asks for two more before the first one has come.
    #[test]
    fn the_parts_right_after_a_far_jump_are_of_its_copy() {
        let mut asking = Asking::default();
        asking.ask(0, 0, 24);
        for part in [100, 101, 102] {
            asking.ask(part, part, 24);
        }
        assert!((100..=102).all(|part| !asking.is_behind(part, part)));
        assert!(asking.is_behind(99, 99));
        // Nothing has come since the jump.
        asking.ask(99, 99, 24);
        assert!(asking.is_behind(99, 99));
        asking.ask(140, 139, 24);
        assert!(asking.is_behind(102, 102) && !asking.is_behind(140, 139));
    }

    /// Whoever is late with a request for the copy before does not begin the new one somewhere else.
    #[test]
    fn a_request_is_asked_of_the_copy_that_it_is_for() {
        let film = Copying::start(even_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.jumps(2, &[24]));
        let session = &film._proxy.session;
        let late = session
            .first_attempt(24, 24, 24, "/hls1/main/24.mp4")
            .unwrap();
        let next = session
            .first_attempt(23, 23, 24, "/hls1/main/23.mp4")
            .unwrap();
        assert_eq!(next.restarts, late.restarts + 1);
        assert!((late.get)("/hls1/main/24.mp4", None).is_err());
        let mut answer = (next.get)("/hls1/main/23.mp4", None).unwrap();
        assert_eq!(answer.body_mut().read_to_string().unwrap(), "at 115");
    }

    /// The one that comes to the server first is the one that the copy begins with.
    #[test]
    fn a_later_request_does_not_overtake_an_earlier_one() {
        let film = Copying::start(even_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.jumps(2, &[24]));
        film.asked();
        let session = &film._proxy.session;
        let first = session
            .first_attempt(10, 10, 24, "/hls1/main/10.mp4")
            .unwrap();
        let given_up = session
            .first_attempt(11, 11, 24, "/hls1/main/11.mp4")
            .unwrap();
        let second = session
            .first_attempt(11, 11, 24, "/hls1/main/11.mp4")
            .unwrap();
        drop(given_up);
        thread::scope(|scope| {
            scope.spawn(|| (second.get)("/hls1/main/11.mp4", None).is_ok());
            thread::sleep(Duration::from_millis(100));
            assert!((first.get)("/hls1/main/10.mp4", None).is_ok());
            drop(first);
        });
        assert_eq!(film.asked(), ["anew", "10", "11"]);
    }

    /// The server would begin at the other one, and then have to go back.
    #[test]
    fn nothing_comes_between_an_earlier_part_and_the_one_that_is_wanted() {
        let film = Copying::start(close_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        let session = &film._proxy.session;
        let both = session
            .first_attempt(12, 11, 24, "/hls1/main/12.mp4")
            .unwrap();
        let far = session
            .first_attempt(38, 38, 24, "/hls1/main/38.mp4")
            .unwrap();
        assert_eq!((both.restarts, far.restarts), (0, 0));
        thread::scope(|scope| {
            assert!((both.get)("/hls1/main/11.mp4", None).is_ok());
            scope.spawn(|| (far.get)("/hls1/main/38.mp4", None).is_ok());
            thread::sleep(Duration::from_millis(100));
            assert!((both.get)("/hls1/main/12.mp4", None).is_ok());
            drop(both);
        });
        assert_eq!(film.asked(), ["11", "12", "38"]);
    }

    /// The one that waits behind it would make the server begin there, and then go back.
    #[test]
    fn a_copy_whose_first_request_fails_does_not_begin_at_the_next_part() {
        let film = Copying::start(close_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        film.fails.store(1, Ordering::Release);
        thread::scope(|scope| {
            let wanted = scope.spawn(|| film.plays(12));
            film.is_asked();
            assert!(film.plays(13));
            assert!(wanted.join().unwrap());
        });
        assert_eq!(film.asked(), ["11", "11", "12", "13"]);
        film.fails.store(1, Ordering::Release);
        thread::scope(|scope| {
            let wanted = scope.spawn(|| film.plays(39));
            film.is_asked();
            assert!(film.plays(40));
            assert!(wanted.join().unwrap(), "the player hears nothing of it");
        });
        assert_eq!(film.asked(), ["39", "39", "40"]);
    }

    /// The time of the next part runs out while the one before is asked for again.
    #[test]
    fn a_part_that_waits_behind_a_second_request_begins_no_copy() {
        let film = Copying::start(close_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        film.fails.store(1, Ordering::Release);
        film.odd.lock().unwrap().slow = Some((12, Duration::from_millis(900)));
        thread::scope(|scope| {
            let wanted = scope.spawn(|| film.plays(12));
            film.is_asked();
            assert!(film.plays(13));
            assert!(wanted.join().unwrap());
        });
        assert_eq!(film.asked(), ["11", "11", "12", "13"]);
    }

    #[test]
    fn only_a_part_right_behind_one_that_is_wanted_waits_for_its_decision() {
        let asking = |copy: usize, open: Vec<usize>| Asking {
            last: *open.last().unwrap(),
            copy: Some(copy),
            open,
            ..Asking::default()
        };
        assert!(asking(0, vec![12, 13]).follows(13, 24));
        assert!(!asking(0, vec![12, 13]).follows(12, 24));
        assert!(!asking(0, vec![12, 20]).follows(20, 24), "another jump");
        assert!(
            !asking(0, vec![13, 12]).follows(12, 24),
            "it would begin first"
        );
        // The player has jumped on, and nobody waits for the first ones.
        assert!(!asking(0, vec![12, 13, 30]).follows(13, 24));
        // Quick steps ahead: those before wait for the copy that runs, and begin none.
        assert!(!asking(100, (101..=105).collect()).follows(105, 24));
    }

    /// A key frame each second, and later one too many: ffmpeg counts right only from the beginning.
    fn dense_keys() -> Vec<f64> {
        let mut keys = vec![0.0];
        keys.extend((2..=30).map(f64::from));
        keys.extend((30..60).map(|key| f64::from(key) + 0.5));
        keys
    }

    /// The same for longer.
    fn denser_keys() -> Vec<f64> {
        let mut keys = vec![0.0];
        keys.extend((2..=61).map(f64::from));
        keys.extend((61..90).map(|key| f64::from(key) + 0.5));
        keys
    }

    /// Only a new copy has to go all the way. A film that plays on asks for each part once.
    #[test]
    fn the_way_to_a_part_is_gone_once() {
        let film = Copying::start(denser_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.plays(0) && film.plays(1) && film.plays(2));
        assert_eq!(film.asked(), ["0", "1", "2"]);
        assert!((50..55).all(|part| film.plays(part)));
        let way = ["26", "anew", "0", "24", "48"];
        let parts = ["50", "51", "52", "53", "54"];
        assert_eq!(film.asked(), [way, parts].concat());
        // The one that has come is there, and so is what lies before it.
        assert!(film.plays(52) && film.plays(40));
        assert_eq!(film.asked(), ["52", "40"]);
    }

    /// Nor is the time that the parts before it took.
    #[test]
    fn a_part_that_fails_after_a_slow_step_is_asked_for_again_too() {
        let film = Copying::start(denser_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        *film.odd.lock().unwrap() = Odd {
            slow: Some((48, TRIES_LAST + Duration::from_millis(300))),
            fails: Some(50),
        };
        let session = &film._proxy.session;
        assert!(session.read("/hls1/main/50.mp4?a=1", None).is_ok());
        let way = ["0", "24", "48", "50"];
        assert_eq!(film.asked(), [&["24", "anew"][..], &way, &way].concat());
    }

    /// What has come is given out again, and the copy goes on from where it is.
    #[test]
    fn a_look_back_at_what_has_come_moves_nothing() {
        let mut keys: Vec<f64> = (0..=30).map(f64::from).collect();
        keys.extend([32.0, 33.0, 33.5, 34.5]);
        let film = Copying::start(keys, 0.0, 99, Duration::ZERO);
        assert!(film.plays(0) && film.plays(30) && film.plays(0));
        assert!(film.plays(32) && film.plays(33));
        assert!(!film.asked().contains(&"anew".to_owned()));
    }

    #[test]
    fn an_earlier_part_that_is_far_away_is_left_in_steps() {
        let film = Copying::start(dense_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0));
        film.asked();
        assert!(film.plays(29) && film.plays(30));
        assert_eq!(film.asked(), ["24", "29", "30"]);
    }

    /// The time in line is not the time of the server.
    #[test]
    fn a_part_that_waited_long_for_its_turn_is_asked_for_again_too() {
        let slow = TRIES_LAST + Duration::from_millis(300);
        let film = Copying::start(even_keys(), 0.0, 99, slow);
        film.is_asked();
        film.odd.lock().unwrap().fails = Some(1);
        let session = &film._proxy.session;
        assert!(session.read("/hls1/main/1.mp4?a=1", None).is_ok());
        assert_eq!(film.asked(), ["0", "1", "1"]);
    }

    /// Each part takes longer than the timer of a jump, and the player asks for a row of them at once.
    #[test]
    fn a_slow_server_that_keeps_up_is_left_alone() {
        let orders: [(&[usize], bool, &[&str]); 4] = [
            (&[1, 2, 3, 4], false, &["1", "2", "3", "4"]),
            (&[1, 3, 2], false, &["1", "3", "2"]),
            // The first one fails once, and the player hears nothing of it.
            (&[1, 2, 3, 4], true, &["1", "1", "2", "3", "4"]),
            (&[4, 3, 2, 1], true, &["4", "4", "3", "2", "1"]),
        ];
        for (order, fails, asked) in orders {
            let film = Copying::start(even_keys(), 0.0, 99, Duration::ZERO);
            assert!(film.plays(0));
            film.asked();
            let slow = if order[0] == 1 {
                JUMP_WAITS
            } else {
                Duration::ZERO
            };
            *film.odd.lock().unwrap() = Odd {
                slow: Some((order[0], slow + Duration::from_millis(300))),
                fails: fails.then_some(order[0]),
            };
            thread::scope(|scope| {
                for part in order {
                    let film = &film;
                    scope.spawn(move || assert!(film.plays(*part)));
                    // The next one only when this one is in line.
                    film.has_in_line(*part);
                }
            });
            assert_eq!(film.asked(), asked);
        }
    }

    /// The server goes there for it as it does for the player.
    #[test]
    fn a_part_that_is_asked_for_again_far_ahead_moves_the_copy_too() {
        let film = Copying::start(even_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0));
        let session = &film._proxy.session;
        session.lose(&mut session.asking.lock().unwrap());
        let first = session.first_attempt(1, 1, 24, "/hls1/main/1.mp4").unwrap();
        let again = session.attempt(31, 31, 24, "/hls1/main/31.mp4").unwrap();
        assert_eq!(again.restarts, first.restarts);
        let behind = session
            .first_attempt(30, 30, 24, "/hls1/main/30.mp4")
            .unwrap();
        assert_eq!(behind.restarts, first.restarts + 1);
    }

    /// Failures and new copies are counted apart: the last try may be the one that begins a copy.
    #[test]
    fn a_copy_that_was_begun_after_failures_is_asked_for_its_part() {
        let film = Copying::start(even_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.plays(0) && film.plays(1) && film.plays(2));
        film.asked();
        film.fails.store(TRIES - 1, Ordering::Release);
        assert!(film.plays(20));
        assert_eq!(film.asked(), ["20", "20", "20", "20", "anew", "20"]);
    }

    /// Where the server has begun is not known then, and what waits may be in any order.
    #[test]
    fn a_part_that_does_not_come_at_all_takes_its_copy_with_it() {
        let film = Copying::start(even_keys(), 0.0, 99, Duration::ZERO);
        assert!(film.plays(0) && film.plays(39));
        film.asked();
        film.fails.store(TRIES, Ordering::Release);
        thread::scope(|scope| {
            let lost = scope.spawn(|| film.plays(10));
            film.has_in_line(10);
            let next = scope.spawn(|| film.plays(12));
            film.has_in_line(12);
            assert!(film.plays(11));
            assert!(next.join().unwrap() && !lost.join().unwrap());
        });
        assert_eq!(film.asked()[..6], ["anew", "10", "10", "10", "10", "anew"]);
        assert!(film.plays(10));
    }

    /// Two parts that the player asks for in the wrong order are no jump.
    #[test]
    fn only_a_part_that_is_far_away_holds_up_another() {
        for (open, part, waits) in [(4, 3, false), (5, 3, true), (5, 4, true), (20, 1, true)] {
            let asking = Asking {
                copy: Some(2),
                open: vec![open, part],
                ..Asking::default()
            };
            assert_eq!(asking.patience(part, 24).is_some(), waits, "{open}, {part}");
        }
        // It plays on after a jump: the first part has come, and three more are asked for.
        let asking = Asking {
            copy: Some(100),
            open: vec![101, 102, 103],
            ..Asking::default()
        };
        assert!((101..=103).all(|part| asking.patience(part, 24).is_none()));
        // The requests come from threads of their own, so their order is not certain.
        for order in 0..24 {
            // Each order of four.
            let (mut left, mut open, mut order) = (vec![101, 102, 103, 104], Vec::new(), order);
            for size in (1..=4).rev() {
                open.push(left.remove(order % size));
                order /= size;
            }
            for open in [
                open.clone(),
                open.into_iter().filter(|at| *at < 104).collect(),
            ] {
                let asking = Asking {
                    copy: Some(100),
                    open: open.clone(),
                    ..Asking::default()
                };
                let mut parts = open.iter();
                assert!(
                    parts.all(|part| asking.patience(*part, 24).is_none()),
                    "{open:?}"
                );
            }
        }
        // A jump of three parts, and many short steps.
        let steps = |open: Vec<usize>| Asking {
            copy: Some(100),
            open,
            ..Asking::default()
        };
        assert!(steps(vec![103]).patience(103, 24).is_some());
        assert!(steps((101..=105).collect()).patience(105, 24).is_some());
        // Back from far away to where the film was.
        assert!(steps(vec![120, 101, 102, 103]).patience(101, 24).is_some());
    }

    /// Without the earlier part ffmpeg would begin at the wrong one, and count wrong.
    #[test]
    fn an_earlier_part_that_fails_is_asked_for_again() {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            Opening {
                start: 15.2,
                cuts: Cuts::Here(Parts::of(vec![0.0, 5.0, 9.0, 9.4, 14.0], 20.0).unwrap()),
                anew: None,
            },
            Subtitles::default(),
            move |path, _| {
                if let Some((_, part)) = path.split_once("hls1/main/") {
                    let part = part.split('.').next().unwrap().to_owned();
                    let mut seen = seen.lock().unwrap();
                    seen.push(part);
                    match seen.len() {
                        1 => return Err(Failure::Unavailable),
                        2 => return Ok(Response::new(ureq::Body::builder().data(""))),
                        _ => {}
                    }
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || (),
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let header = list.split('"').nth(1).unwrap();
        assert!(load(&url, header, "").ends_with("init"));
        assert_eq!(*asked.lock().unwrap(), ["1", "1", "1", "2", "-1"]);
    }

    #[test]
    fn the_part_after_the_last_one_is_asked_for_again() {
        let mut asking = Asking::default();
        asking.ask(20, 20, 24);
        asking.ask(19, 19, 24);
        assert!(asking.wants_again(19) && asking.wants_again(20) && asking.wants_again(18));
        assert!(!asking.wants(20), "but it begins no copy of its own");
        assert!(asking.wants_again(22) && !asking.wants_again(23));
        assert!(asking.wants_again(16) && !asking.wants_again(15));
    }

    /// An MP4 film whose edit list moves the picture by 5 ms, with a key frame every 5 s.
    fn moved_keys() -> Vec<f64> {
        let later = (1..40).map(|at| f64::from(at) * 5.0 + 0.005);
        std::iter::once(0.0).chain(later).collect()
    }

    /// The part with 180.5 s is number 36, and the player reads the one before it too.
    #[test]
    fn a_film_whose_first_part_is_a_little_longer_asks_for_no_part_too_many() {
        let film = Copying::start(moved_keys(), 180.5, 99, Duration::ZERO);
        assert_eq!(film.asked(), ["35"]);
    }

    /// 180.0 s is the last picture of part 35. The film opens 5 ms later, at part 36.
    #[test]
    fn a_film_that_goes_on_right_before_a_part_opens_at_it() {
        let film = Copying::start(moved_keys(), 180.0, 99, Duration::ZERO);
        assert_eq!(film.asked(), ["35"]);
        let master = load(&film.url, film.url.path(), "");
        assert!(
            master.contains("#EXT-X-START:TIME-OFFSET=180.005,"),
            "{master}"
        );
        // A place that a viewer can tell apart stays.
        let film = Copying::start(moved_keys(), 179.9, 99, Duration::ZERO);
        let master = load(&film.url, film.url.path(), "");
        assert!(
            master.contains("#EXT-X-START:TIME-OFFSET=179.900,"),
            "{master}"
        );
    }

    /// No copy runs yet that the first part would have to wait for.
    #[test]
    fn a_film_that_goes_on_from_its_middle_is_copied_once() {
        let slow = Duration::from_millis(1800);
        for start in [60.0, 180.0] {
            let film = Copying::start(even_keys(), start, 99, slow);
            let first = film.asked();
            assert_eq!(first.len(), 1, "{first:?}");
            let part = first[0].parse().unwrap();
            assert!(film.plays(part) && film.plays(part + 1));
            assert_eq!(film.asked(), [(part + 1).to_string()]);
        }
    }

    /// Of the copy that has begun for another place it asks the earlier part first again.
    #[test]
    fn a_small_step_back_after_a_jump_keeps_the_clock() {
        let film = Copying::start(close_keys(), 0.0, 4, Duration::ZERO);
        assert!(film.jumps(2, &[14, 12]));
        assert!(film.plays(13) && film.plays(14) && film.plays(15));
        assert_eq!(
            film.asked(),
            ["14", "anew", "11", "12", "14", "13", "14", "15"]
        );
    }

    /// The part that is asked for ahead of the player is reached from an earlier one too.
    #[test]
    fn a_film_that_opens_at_a_part_between_close_key_frames_asks_for_an_earlier_one_first() {
        let id = Uuid::new_v4();
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            Opening {
                // The player goes back by the longest part, to the one at 9 s.
                start: 15.2,
                cuts: Cuts::Here(Parts::of(vec![0.0, 5.0, 9.0, 9.4, 14.0], 20.0).unwrap()),
                anew: None,
            },
            Subtitles::default(),
            move |path, _| {
                if let Some((_, part)) = path.split_once("hls1/main/") {
                    let part = part.split('.').next().unwrap().to_owned();
                    seen.lock().unwrap().push(part);
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || (),
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let header = list.split('"').nth(1).unwrap();
        assert!(load(&url, header, "").ends_with("init"));
        let part = list.lines().filter(|line| line.starts_with('/')).nth(2);
        assert!(load(&url, part.unwrap(), "").ends_with("part"));
        assert_eq!(*asked.lock().unwrap(), ["1", "2", "-1"]);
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
        let parts: Vec<_> = list.lines().filter(|l| l.starts_with('/')).collect();
        load(&url, init, "");
        assert!(load(&url, parts[0], "").ends_with("part"));
        assert_eq!(
            *asked.lock().unwrap(),
            ["master.m3u8", "main.m3u8", "-1.mp4", "0.mp4"],
            "from the start init and first segment are primed once"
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

    #[test]
    fn proxy_primes_startup_ahead_of_player_for_start_and_resume() {
        for (start, expected) in [
            (0.0, ["master.m3u8", "main.m3u8", "-1.mp4", "0.mp4"]),
            (22.0, ["master.m3u8", "main.m3u8", "1.mp4", "-1.mp4"]),
        ] {
            let (_proxy, url, asked) = play_film(start);
            // Priming completes before AVPlayer makes its first loopback request.
            until("it has come so far", || asked.lock().unwrap().len() >= 4);
            assert_eq!(*asked.lock().unwrap(), expected, "start={start}");
            // AVPlayer's requests are served from the primed cache without duplicate upstream calls.
            let master = load(&url, url.path(), "");
            let list = load(&url, master.lines().last().unwrap(), "");
            let init = list
                .split("URI=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap();
            let parts: Vec<_> = list.lines().filter(|l| l.starts_with('/')).collect();
            let target = if start > 0.0 { parts[1] } else { parts[0] };
            assert!(load(&url, init, "").ends_with("init"));
            assert!(load(&url, target, "").ends_with("part"));
            assert_eq!(*asked.lock().unwrap(), expected, "no duplicate calls");
        }
    }

    #[test]
    fn dropping_proxy_cancels_priming_and_runs_stop() {
        let id = Uuid::new_v4();
        let (stopped_tx, stopped_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                seen.lock().unwrap().push(path.to_owned());
                let _ = started_tx.send(());
                let _ = release_rx.lock().unwrap().recv_timeout(PATIENCE);
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            move || {
                let _ = stopped_tx.send(());
            },
        )
        .unwrap();
        started_rx.recv_timeout(PATIENCE).unwrap();
        drop(proxy);
        stopped_rx.recv_timeout(PATIENCE).unwrap();
        release_tx.send(()).unwrap();
        // Once more, after the request that was on its way.
        stopped_rx.recv_timeout(PATIENCE).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            calls.lock().unwrap().len(),
            1,
            "priming stops after drop and does not fetch main/segments"
        );
    }

    #[test]
    fn failed_prime_does_not_stick_and_retry_succeeds() {
        let id = Uuid::new_v4();
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&attempts);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                if path.ends_with("master.m3u8") && seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(Failure::Unavailable);
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || {},
        )
        .unwrap();
        until("it has come so far", || {
            attempts.load(Ordering::SeqCst) >= 1
        });
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.starts_with("HTTP/1.1 200"), "{master}");
        assert!(attempts.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn drop_during_inflight_prime_calls_stop_again_after_prime_finishes() {
        let id = Uuid::new_v4();
        let stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stops_clone = Arc::clone(&stops);
        let (in_get_tx, in_get_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                let _ = in_get_tx.send(());
                let _ = release_rx.lock().unwrap().recv_timeout(PATIENCE);
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            move || {
                stops_clone.fetch_add(1, Ordering::SeqCst);
            },
        )
        .unwrap();
        in_get_rx.recv_timeout(PATIENCE).unwrap();
        drop(proxy);
        until("it has come so far", || stops.load(Ordering::SeqCst) >= 1);
        assert_eq!(
            stops.load(Ordering::SeqCst),
            1,
            "listener calls stop immediately"
        );
        let _ = release_tx.send(());
        until("it has come so far", || stops.load(Ordering::SeqCst) >= 2);
        assert_eq!(
            stops.load(Ordering::SeqCst),
            2,
            "primer calls stop again when an in-flight request finishes after drop"
        );
    }

    #[test]
    fn init_with_range_waits_for_inflight_resume_segment() {
        let id = Uuid::new_v4();
        let order = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&order);
        let (seg_started_tx, seg_started_rx) = mpsc::channel();
        let (seg_release_tx, seg_release_rx) = mpsc::channel();
        let seg_release_rx = Arc::new(Mutex::new(seg_release_rx));
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(22.0),
            Subtitles::default(),
            move |path, range| {
                let name = path.split('?').next().unwrap().rsplit('/').next().unwrap();
                if name == "1.mp4" {
                    let _ = seg_started_tx.send(());
                    let _ = seg_release_rx.lock().unwrap().recv_timeout(PATIENCE);
                }
                seen.lock()
                    .unwrap()
                    .push((name.to_owned(), range.map(str::to_owned)));
                if range.is_some() {
                    Ok(Response::builder()
                        .status(206)
                        .header("Content-Range", "bytes 0-3/4")
                        .header("Content-Length", "4")
                        .body(ureq::Body::builder().data("init"))
                        .unwrap())
                } else {
                    Ok(Response::new(ureq::Body::builder().data(film(path))))
                }
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        seg_started_rx.recv_timeout(PATIENCE).unwrap();
        let url_clone = url.clone();
        let init_thread = thread::spawn(move || load(&url_clone, &init, "Range: bytes=0-3\r\n"));
        thread::sleep(Duration::from_millis(50));
        // While 1.mp4 is still in-flight, -1.mp4 must not have been sent upstream.
        assert!(
            !order.lock().unwrap().iter().any(|(n, _)| n == "-1.mp4"),
            "{:?}",
            *order.lock().unwrap()
        );
        let _ = seg_release_tx.send(());
        let reply = init_thread.join().unwrap();
        assert!(reply.starts_with("HTTP/1.1 206"), "{reply}");
        let log = order.lock().unwrap();
        let seg_pos = log.iter().position(|(n, _)| n == "1.mp4").unwrap();
        let init_pos = log.iter().position(|(n, _)| n == "-1.mp4").unwrap();
        assert!(
            seg_pos < init_pos,
            "segment must precede ranged init: {log:?}"
        );
    }

    #[test]
    fn drop_returns_quickly_while_listed_fetch_is_blocked() {
        let id = Uuid::new_v4();
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&attempts);
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(22.0),
            Subtitles::default(),
            move |path, _| {
                // Fail prime's master fetch once so main is loaded on demand (leaving First::Listed).
                if path.ends_with("master.m3u8") && seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(Failure::Unavailable);
                }
                if path.contains("/1.mp4") {
                    let _ = blocked_tx.send(());
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || {},
        )
        .unwrap();
        until("it has come so far", || {
            attempts.load(Ordering::SeqCst) >= 1
        });
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        let url_clone = url.clone();
        let _init_thread = thread::spawn(move || {
            let _ = load(&url_clone, &init, "");
        });
        blocked_rx.recv_timeout(PATIENCE).unwrap();
        let started = Instant::now();
        drop(proxy);
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        assert!(
            elapsed < Duration::from_secs(2),
            "Proxy::drop blocked on First::Listed upstream I/O: {elapsed:?}"
        );
    }

    #[test]
    fn waiting_init_does_not_call_upstream_after_drop() {
        let id = Uuid::new_v4();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let (seg_started_tx, seg_started_rx) = mpsc::channel();
        let (seg_release_tx, seg_release_rx) = mpsc::channel();
        let seg_release_rx = Arc::new(Mutex::new(seg_release_rx));
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(22.0),
            Subtitles::default(),
            move |path, _| {
                let name = path.split('?').next().unwrap().rsplit('/').next().unwrap();
                seen.lock().unwrap().push(name.to_owned());
                if name == "1.mp4" {
                    let _ = seg_started_tx.send(());
                    let _ = seg_release_rx.lock().unwrap().recv_timeout(PATIENCE);
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        seg_started_rx.recv_timeout(PATIENCE).unwrap();
        let url_clone = url.clone();
        let init_thread = thread::spawn(move || load(&url_clone, &init, ""));
        thread::sleep(Duration::from_millis(50));
        drop(proxy);
        let _ = seg_release_tx.send(());
        let _ = init_thread.join();
        thread::sleep(Duration::from_millis(50));
        assert!(
            !calls.lock().unwrap().iter().any(|n| n == "-1.mp4"),
            "waiting -1.mp4 must not hit upstream after drop: {:?}",
            *calls.lock().unwrap()
        );
    }

    #[test]
    fn failed_primed_init_stops_primer_and_returns_502_once_then_retries() {
        let id = Uuid::new_v4();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let init_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts = Arc::clone(&init_attempts);
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            move |path, _| {
                let name = path.split('?').next().unwrap().rsplit('/').next().unwrap();
                seen.lock().unwrap().push(name.to_owned());
                if name == "-1.mp4" {
                    if attempts.fetch_add(1, Ordering::AcqRel) == 0 {
                        return Ok(Response::builder()
                            .status(500)
                            .body(ureq::Body::builder().data(""))
                            .unwrap());
                    }
                    return Ok(Response::new(ureq::Body::builder().data("init-recovered")));
                }
                Ok(Response::new(ureq::Body::builder().data(film(path))))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        let list = load(&url, master.lines().last().unwrap(), "");
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        // First player request gets 502 from the one-shot Failed slot without hitting upstream again.
        let first = load(&url, &init, "");
        assert!(first.starts_with("HTTP/1.1 502"), "{first}");
        let log = calls.lock().unwrap().clone();
        assert_eq!(
            log,
            ["master.m3u8", "main.m3u8", "-1.mp4"],
            "primer must not fetch 0.mp4 or repeat -1.mp4 after first failure: {log:?}"
        );
        // A later retry goes to upstream normally and succeeds.
        let retry = load(&url, &init, "");
        assert!(
            retry.starts_with("HTTP/1.1 200") && retry.ends_with("init-recovered"),
            "{retry}"
        );
    }

    #[test]
    fn shutdown_sets_done_and_wakes_waiters_before_stop() {
        let id = Uuid::new_v4();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            |_, _| Err(Failure::Unavailable),
            || {},
        )
        .unwrap();
        let session = Arc::clone(&proxy.session);
        {
            let mut prime = session.prime.lock().unwrap();
            prime
                .playlists
                .insert("/fake/master.m3u8".into(), Slot::Pending);
        }
        let waiter_session = Arc::clone(&session);
        let waiter =
            thread::spawn(move || waiter_session.take_primed_playlist("/fake/master.m3u8"));
        thread::sleep(Duration::from_millis(30));
        session.shutdown();
        assert!(session.done.load(Ordering::Acquire));
        assert!(waiter.join().unwrap().is_none());
    }

    #[test]
    fn cancel_primed_master_unblocks_waiting_playlist_request() {
        let id = Uuid::new_v4();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            at(0.0),
            Subtitles::default(),
            |_, _| Err(Failure::Unavailable),
            || {},
        )
        .unwrap();
        let session = Arc::clone(&proxy.session);
        let key = "/unspawned/master.m3u8".to_owned();
        {
            let mut prime = session.prime.lock().unwrap();
            prime.playlists.insert(key.clone(), Slot::Pending);
        }
        let waiter_session = Arc::clone(&session);
        let waiter_key = key.clone();
        let waiter = thread::spawn(move || waiter_session.take_primed_playlist(&waiter_key));
        thread::sleep(Duration::from_millis(30));
        session.cancel_primed_master(&key);
        assert!(waiter.join().unwrap().is_none());
    }
}
