//! What changed on the server while the player is open (#1917).
//!
//! The server tells a signed-in client about new and removed titles over one WebSocket. The thread
//! that listens there reads what is new before anybody hears of it, so a shell only looks at a number
//! and then takes what is ready. It never waits for the server.
//!
//! The access key goes in the `Authorization` header. It is not in the address, where a proxy could
//! write it down.
mod lists;

use super::Failure;
use super::server::Server;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{HandshakeError, Message, WebSocket};
use uuid::Uuid;

const CONNECT: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(5 * 60);
/// A connection that lasted so long was a good one: the next pause is short again.
const LASTED: Duration = Duration::from_secs(60);
/// A server that says nothing for so long is gone, although nobody closed the connection. It answers
/// every [`BEAT`].
const SILENCE: Duration = Duration::from_secs(90);
const BEAT: Duration = Duration::from_secs(30);
/// The titles of one season arrive in several messages. They are one change.
const QUIET: Duration = Duration::from_millis(300);
const LONGEST_WAIT: Duration = Duration::from_secs(1);
/// How soon it is seen that what changed was read.
const LOOK: Duration = Duration::from_millis(50);
/// With more titles than this it is cheaper to compare what was read.
const MANY: usize = 400;
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) use lists::{FolderNews, Lists, News as ListNews};

type Watcher = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Shared {
    number: AtomicU64,
    watchers: Mutex<Vec<Watcher>>,
    reconnected: Mutex<Vec<Watcher>>,
    line: Mutex<Weak<Line>>,
    /// Changed together with the line only.
    rests: AtomicBool,
}

/// How a shell learns that there is something new. It stays valid for as long as the client, whoever
/// is signed in, and needs no turn among the requests. Nothing here waits.
#[derive(Clone, Default)]
pub struct News(Arc<Shared>);

impl News {
    /// It grows when something new has been read. It never gets smaller.
    #[must_use]
    pub fn number(&self) -> u64 {
        self.0.number.load(Ordering::Acquire)
    }

    /// Call `watcher` each time the number has grown, on a thread of the client. It may not wait.
    pub fn on_change(&self, watcher: impl Fn() + Send + Sync + 'static) {
        lock(&self.0.watchers).push(Arc::new(watcher));
    }

    /// Call `watcher` when the event connection is restored, on its own thread.
    pub fn on_reconnect(&self, watcher: impl Fn() + Send + Sync + 'static) {
        lock(&self.0.reconnected).push(Arc::new(watcher));
    }

    /// The network is back, or another one, or the computer woke up. The old connection is worth
    /// nothing then, and the pause before the next one is over.
    pub fn network_changed(&self) {
        if let Some(line) = lock(&self.0.line).upgrade() {
            line.begin_again();
        }
    }

    /// No connection while the viewer is private. Afterwards what was missed is compared. It says
    /// nothing to the server and ends nothing else, so what plays goes on.
    pub fn rest(&self, rests: bool) {
        let line = lock(&self.0.line);
        self.0.rests.store(rests, Ordering::Release);
        if let Some(line) = line.upgrade() {
            line.cut(|position| {
                position.rests = rests;
                position.again |= !rests;
            });
        }
    }

    pub(super) fn grow(&self) {
        self.0.number.fetch_add(1, Ordering::AcqRel);
        let watchers = lock(&self.0.watchers).clone();
        for watcher in watchers {
            watcher();
        }
    }
}

/// What the server said since the last time it was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Change {
    pub(super) added: HashSet<Uuid>,
    pub(super) updated: HashSet<Uuid>,
    pub(super) removed: HashSet<Uuid>,
    /// Folders and libraries that something came to or went from.
    pub(super) folders: HashSet<Uuid>,
    /// Something may have been missed, so everything that was read is compared.
    pub(super) compare: bool,
}

impl Change {
    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Something became of one of these.
    fn touches<'a>(&self, rows: impl IntoIterator<Item = &'a Uuid>) -> bool {
        let mut rows = rows.into_iter();
        rows.any(|row| self.updated.contains(row) || self.removed.contains(row))
    }

    /// What could not be read is read together with what came since.
    fn also(&mut self, mut unread: Self) {
        self.compare |= unread.compare;
        // A title that came back since is not gone, and one that went since is not new.
        let back = unread.removed.intersection(&self.added);
        self.updated.extend(back);
        unread.removed.retain(|id| !self.added.contains(id));
        unread.added.retain(|id| !self.removed.contains(id));
        self.added.extend(unread.added);
        self.updated.extend(unread.updated);
        self.removed.extend(unread.removed);
        self.folders.extend(unread.folders);
        if self.compare {
            *self = Self::everything();
        }
    }

    fn everything() -> Self {
        Self {
            compare: true,
            ..Self::default()
        }
    }

    fn note(&mut self, data: &Value) {
        if self.compare {
            return;
        }
        let ids = |name: &str| {
            let list = data[name].as_array().into_iter().flatten();
            list.filter_map(|id| Uuid::parse_str(id.as_str()?).ok())
                .collect::<Vec<_>>()
        };
        self.added.extend(ids("ItemsAdded"));
        self.updated.extend(ids("ItemsUpdated"));
        self.removed.extend(ids("ItemsRemoved"));
        // One that went and came back can be another film under the same number.
        let back = self.removed.intersection(&self.added);
        self.updated.extend(back);
        for name in ["FoldersAddedTo", "FoldersRemovedFrom", "CollectionFolders"] {
            self.folders.extend(ids(name));
        }
        if self.added.len() + self.updated.len() + self.removed.len() > MANY {
            *self = Self::everything();
        }
    }
}

#[derive(Default)]
struct Position {
    over: bool,
    again: bool,
    rests: bool,
    stream: Option<TcpStream>,
}

/// The connection of one sign-in under one content policy, as those see it who end it. That never
/// waits for the server, or for the thread.
#[derive(Default)]
pub(super) struct Line {
    position: Mutex<Position>,
    moved: Condvar,
}

impl Line {
    pub(super) fn hang_up(&self) {
        self.cut(|position| position.over = true);
    }

    fn begin_again(&self) {
        self.cut(|position| position.again = true);
    }

    fn cut(&self, why: impl FnOnce(&mut Position)) {
        let mut position = lock(&self.position);
        why(&mut position);
        if let Some(stream) = position.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.moved.notify_all();
    }

    /// Whether the connection that there is may go on.
    fn goes_on(&self) -> bool {
        let position = lock(&self.position);
        !position.over && !position.again && !position.rests
    }

    fn is_over(&self) -> bool {
        lock(&self.position).over
    }

    /// From now on whoever ends the line ends this stream. Not when it is over already.
    fn holds(&self, stream: &TcpStream) -> bool {
        let mut position = lock(&self.position);
        if position.over || position.rests {
            return false;
        }
        position.again = false; // this is the new attempt
        position.stream = stream.try_clone().ok();
        position.stream.is_some()
    }

    /// Wait until there may be a connection. True when that took any time.
    fn awake(&self) -> bool {
        let position = lock(&self.position);
        let rested = position.rests;
        drop(
            self.moved
                .wait_while(position, |now| now.rests && !now.over)
                .unwrap_or_else(PoisonError::into_inner),
        );
        rested
    }

    /// Whether the pause was cut short because the network is another one.
    fn pause(&self, length: Duration) -> bool {
        let mut position = lock(&self.position);
        position.stream = None;
        let (mut position, _) = self
            .moved
            .wait_timeout_while(position, length, |now| !now.over && !now.again)
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut position.again)
    }
}

/// Ends the line when it is dropped.
pub(super) struct Connection(Arc<Line>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.hang_up();
    }
}

enum Refusal {
    /// Nobody answered, or the server is just starting.
    Away,
    /// It knows no such connection, or a proxy lets none through.
    Unknown,
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

fn tcp(socket: &Socket) -> Option<&TcpStream> {
    match socket.get_ref() {
        MaybeTlsStream::Rustls(stream) => Some(&stream.sock),
        MaybeTlsStream::Plain(stream) => Some(stream),
        _ => None,
    }
}

fn open(server: &Server, line: &Line) -> Result<Socket, Refusal> {
    let (request, addresses) = server.socket().ok_or(Refusal::Away)?;
    let stream = addresses
        .iter()
        .find_map(|address| TcpStream::connect_timeout(address, CONNECT).ok())
        .ok_or(Refusal::Away)?;
    let ready = stream
        .set_nodelay(true)
        .and_then(|()| stream.set_read_timeout(Some(CONNECT)))
        .and_then(|()| stream.set_write_timeout(Some(CONNECT)));
    if ready.is_err() || !line.holds(&stream) {
        return Err(Refusal::Away);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    match tungstenite::client_tls_with_config(request, stream, Some(config), None) {
        Ok((socket, _)) => Ok(socket),
        Err(HandshakeError::Failure(tungstenite::Error::Http(reply)))
            if !reply.status().is_server_error() =>
        {
            Err(Refusal::Unknown)
        }
        Err(HandshakeError::Failure(tungstenite::Error::Protocol(_))) => Err(Refusal::Unknown),
        Err(_) => Err(Refusal::Away),
    }
}

/// Reads what changed, so that it can be taken without the server. True when a shell has to know.
pub(super) type Read = Box<dyn Fn(&Arc<Server>, &Change) -> Result<bool, Failure> + Send + Sync>;

struct Listener {
    line: Arc<Line>,
    server: Weak<Server>,
    news: News,
    read: Read,
    /// The lists may be older than the first connection.
    missed: bool,
}

impl Listener {
    fn server(&self) -> Option<Arc<Server>> {
        let server = self.server.upgrade()?;
        (!self.line.is_over() && !server.stopped()).then_some(server)
    }

    fn run(self: Arc<Self>) {
        let first = Duration::from_secs(1);
        let mut pause = first;
        // A title that came before the first connection is in the lists that are read meanwhile: the
        // server collects its changes for longer than it takes to connect. After that they can be
        // missed.
        let mut missed = self.missed;
        let mut reconnecting = false;
        loop {
            missed |= self.line.awake();
            let Some(server) = self.server() else { return };
            let begun = Instant::now();
            match open(&server, &self.line) {
                Ok(socket) => {
                    drop(server);
                    if reconnecting {
                        let watchers = lock(&self.news.0.reconnected).clone();
                        for watcher in watchers {
                            watcher();
                        }
                    }
                    self.listen(socket, std::mem::replace(&mut missed, true));
                    if begun.elapsed() > LASTED {
                        pause = first;
                    }
                }
                Err(refusal) => {
                    drop(server);
                    missed = true;
                    if matches!(refusal, Refusal::Unknown) {
                        pause = LONGEST_PAUSE;
                    }
                }
            }
            reconnecting = true;
            if self.line.pause(pause) {
                pause = first;
            } else {
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
    }

    /// Until the connection ends. What changed is read beside it: that can take longer than either
    /// end waits for a sign of the other. A reading that is under way at the end asks nothing more, and
    /// nobody waits for it: the next connection compares everything.
    fn listen(self: &Arc<Self>, mut socket: Socket, missed: bool) {
        struct Ends(Arc<AtomicBool>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let ended = Arc::new(AtomicBool::new(false));
        let _ends = Ends(Arc::clone(&ended));
        let mut change = match missed {
            true => Change::everything(),
            false => Change::default(),
        };
        // When it is read: soon after the last message, but not much later than the first.
        let mut due = missed.then(Instant::now);
        let mut latest = due;
        let mut failures = 0;
        let mut reading: Option<std::sync::mpsc::Receiver<(Change, Result<bool, Failure>)>> = None;
        let mut heard = Instant::now();
        let mut every = BEAT;
        let mut beat = heard + every;
        loop {
            let now = Instant::now();
            if let Some(answer) = &reading {
                match answer.try_recv() {
                    Ok((_, Ok(told))) => {
                        (reading, failures) = (None, 0);
                        // It may have been cut while the server was asked: then nobody hears of it.
                        if told && self.line.goes_on() && self.server().is_some() {
                            self.news.grow();
                        }
                    }
                    Ok((unread, Err(_))) => {
                        reading = None;
                        change.also(unread);
                        failures += 1;
                        let wait = Duration::from_secs(1 << failures.min(9));
                        due = Some(Instant::now() + wait.min(LONGEST_PAUSE));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if reading.is_none() && due.is_some_and(|due| due <= now) {
                let Some(server) = self.server() else { return };
                let asked = std::mem::take(&mut change);
                (due, latest) = (None, None);
                let (answers, answer) = std::sync::mpsc::channel();
                let (me, ended) = (Arc::clone(self), Arc::clone(&ended));
                let line = Arc::clone(&self.line);
                let wanted = Arc::new(move || !ended.load(Ordering::Acquire) && line.goes_on());
                let begun = std::thread::Builder::new()
                    .name("okp-jellyfin-read".to_owned())
                    .spawn(move || {
                        let told =
                            super::server::while_wanted(wanted, || (me.read)(&server, &asked));
                        let _ = answers.send((asked, told));
                    });
                if begun.is_err() {
                    return;
                }
                reading = Some(answer);
            }
            if beat <= now {
                if socket
                    .send(Message::text(
                        json!({"MessageType":"KeepAlive"}).to_string(),
                    ))
                    .is_err()
                {
                    return;
                }
                beat = now + every;
            }
            if heard.elapsed() > SILENCE {
                return;
            }
            let until = match (&reading, due) {
                (Some(_), _) => beat.min(now + LOOK),
                (None, Some(due)) => due.min(beat),
                (None, None) => beat,
            };
            let wait = until
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            if tcp(&socket).is_none_or(|stream| stream.set_read_timeout(Some(wait)).is_err()) {
                return;
            }
            let text = match socket.read() {
                Ok(Message::Text(text)) => text,
                Ok(Message::Close(_)) => return,
                Ok(_) => {
                    heard = Instant::now();
                    continue;
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => return,
            };
            heard = Instant::now();
            let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            match message["MessageType"].as_str() {
                Some("LibraryChanged") => {
                    change.note(&message["Data"]);
                    if !change.is_empty() && failures == 0 {
                        let latest = *latest.get_or_insert(heard + LONGEST_WAIT);
                        due = Some(latest.min(heard + QUIET));
                    }
                }
                // The server closes a connection that says nothing for so many seconds.
                Some("ForceKeepAlive") => {
                    let limit = message["Data"].as_u64().unwrap_or(60).clamp(2, 600);
                    every = BEAT.min(Duration::from_millis(limit * 500));
                    beat = heard;
                }
                _ => {}
            }
        }
    }
}

impl News {
    /// Listen for the account of `server` until the connection is dropped or the viewer signs out.
    /// `missed`: something was read before.
    pub(super) fn listen(
        &self,
        server: &Arc<Server>,
        missed: bool,
        read: Read,
    ) -> Option<Connection> {
        let line = Arc::new(Line::default());
        server.term.ends_with(&line);
        {
            let mut current = lock(&self.0.line);
            lock(&line.position).rests = self.0.rests.load(Ordering::Acquire);
            *current = Arc::downgrade(&line);
        }
        let listener = Arc::new(Listener {
            line: Arc::clone(&line),
            server: Arc::downgrade(server),
            news: self.clone(),
            read,
            missed,
        });
        let connection = Connection(line);
        std::thread::Builder::new()
            .name("okp-jellyfin-news".to_owned())
            .spawn(move || listener.run())
            .ok()
            .map(|_| connection)
    }
}

impl News {
    /// Follow `lists` as long as the connection lives.
    pub(super) fn follow(
        &self,
        server: &Arc<Server>,
        missed: bool,
        lists: &Lists,
    ) -> Option<Connection> {
        let (lists, news) = (lists.clone(), self.clone());
        let read = move |server: &Arc<Server>, change: &Change| {
            let result = lists.refresh(server, change);
            // What was found out before a question failed does not wait for its answer: above all what
            // is hidden now.
            if result.is_err() && super::server::is_wanted() && lists.owes() {
                news.grow();
            }
            result
        };
        self.listen(server, missed, Box::new(read))
    }
}

#[cfg(test)]
mod tests;
