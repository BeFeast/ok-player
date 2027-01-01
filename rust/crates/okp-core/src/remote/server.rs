//! The listener: a few plain threads, bounded in number and in time.
use super::catalogue::RemoteCatalogue;
use super::episodes::Episodes;
use super::http::{self, ApiError, ReadError};
use super::pairing::Pairing;
use super::player::Player;
use super::signed::Session;
use super::tls::Channel;
use super::{DEFAULT_PORT, HostState, RemoteHost, RemoteProfile, api, net};
use crate::youtube_browse::YoutubeBrowseClient;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 32;
/// One device cannot take every place.
const MAX_PER_PEER: usize = 16;
/// Devices that never showed a token get a few places each and half of all
/// together, so that they cannot keep a paired phone out.
const MAX_PER_STRANGER: usize = 4;
const MAX_STRANGERS: usize = 16;
const MAX_KNOWN: usize = 64;
/// Refused connections whose answer is on its way, and how long and for how much input
/// each of them is kept. One more is closed at once.
const MAX_LEAVING: usize = 16;
const LEAVING_TIME: Duration = Duration::from_secs(1);
const LEAVING_BYTES: usize = http::MAX_REQUEST;

pub struct RemoteOptions {
    /// Every interface by default. The peer address is checked per connection.
    pub address: Ipv4Addr,
    /// If this port is taken the system picks a free one.
    pub port: u16,
    pub youtube: YoutubeBrowseClient,
    /// Time since any fixed start, for pairing. A test supplies its own.
    pub clock: Arc<dyn Fn() -> Duration + Send + Sync>,
}

impl Default for RemoteOptions {
    fn default() -> Self {
        let start = Instant::now();
        Self {
            address: Ipv4Addr::UNSPECIFIED,
            port: DEFAULT_PORT,
            youtube: YoutubeBrowseClient::default(),
            clock: Arc::new(move || start.elapsed()),
        }
    }
}

pub(super) struct Shared {
    pub(super) host: Arc<dyn RemoteHost>,
    pub(super) profile: Arc<RemoteProfile>,
    pub(super) catalogue: Arc<RemoteCatalogue>,
    pub(super) episodes: Episodes,
    pub(super) player: Player,
    pub(super) joining: super::users::Joining,
    pub(super) session: Session,
    pub(super) port: u16,
    pairing: Mutex<Pairing>,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
    stopping: AtomicBool,
    connections: Mutex<Connections>,
}

struct Connection {
    peer: IpAddr,
    stream: TcpStream,
    /// It has not sent a whole request yet.
    silent: bool,
}

#[derive(Default)]
struct Connections {
    next: u64,
    open: HashMap<u64, Connection>,
    /// Where a paired phone last asked from, oldest first.
    known: VecDeque<IpAddr>,
    workers: Vec<JoinHandle<()>>,
    /// One thread closes them. It runs while there are any.
    leaving: Vec<Leaving>,
}

/// A connection that was refused. Closing with unread input resets it, and Windows then
/// drops an answer that the phone has not read yet. So what the phone sends is taken and
/// thrown away for a moment. It has no place and no thread of its own.
struct Leaving {
    /// It does not block.
    stream: TcpStream,
    until: Instant,
    bytes_left: usize,
}

impl Leaving {
    fn stays(&mut self, now: Instant) -> bool {
        let mut sink = [0; 4096];
        while now < self.until {
            match self.stream.read(&mut sink) {
                Ok(0) => return false,
                Ok(count) if count > self.bytes_left => return false,
                Ok(count) => self.bytes_left -= count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
            }
        }
        false
    }
}

/// `stream` has its refusal and does not block.
fn see_off(stream: TcpStream, shared: &Arc<Shared>) {
    let mut connections = shared.connections();
    if connections.leaving.len() >= MAX_LEAVING {
        return;
    }
    let _ = stream.shutdown(Shutdown::Write);
    connections.leaving.push(Leaving {
        stream,
        until: Instant::now() + LEAVING_TIME,
        bytes_left: LEAVING_BYTES,
    });
    if connections.leaving.len() > 1 {
        return; // the thread runs
    }
    let closing = Arc::clone(shared);
    let thread = std::thread::Builder::new()
        .name("okp-remote-leaving".to_owned())
        .spawn(move || close_leaving(&closing));
    match thread {
        Ok(thread) => connections.workers.push(thread),
        Err(_) => connections.leaving.clear(),
    }
}

/// Until nobody is leaving any more.
fn close_leaving(shared: &Shared) {
    loop {
        let mute = shared.mute();
        let mut connections = shared.connections();
        if mute {
            connections.leaving.clear();
        }
        let now = Instant::now();
        connections.leaving.retain_mut(|leaving| leaving.stays(now));
        if connections.leaving.is_empty() {
            return;
        }
        drop(connections);
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Shared {
    pub(super) fn now(&self) -> Duration {
        (self.clock)()
    }

    /// Whoever asks now learns nothing, not even that a player is here.
    fn mute(&self) -> bool {
        self.stopping() || self.host.private_session()
    }

    pub(super) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(super) fn pairing(&self) -> MutexGuard<'_, Pairing> {
        self.pairing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn state(&self) -> Value {
        self.view(&self.host.state())
    }

    /// What a phone sees when the shell says this.
    pub(super) fn view(&self, state: &HostState) -> Value {
        let now = self.now();
        let around = self.host.features().episodes.then(|| {
            self.episodes.look(&self.host, &self.catalogue, state, now);
            self.episodes.around(state).unwrap_or_default()
        });
        self.player
            .state(state, around.as_ref(), &self.catalogue, now)
    }

    /// A paired phone asked from this address.
    fn recognize(&self, peer: IpAddr) {
        let mut connections = self.connections();
        if connections.known.contains(&peer) {
            return;
        }
        if connections.known.len() >= MAX_KNOWN {
            connections.known.pop_front();
        }
        connections.known.push_back(peer);
    }

    fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Running from `start` until `close` or drop.
pub struct RemoteServer {
    pub(super) shared: Arc<Shared>,
    listener: Option<JoinHandle<()>>,
}

impl RemoteServer {
    pub fn start(
        host: Arc<dyn RemoteHost>,
        profile: Arc<RemoteProfile>,
        options: RemoteOptions,
    ) -> io::Result<Self> {
        // macOS and Windows ask whoever sits there whether a program that listens on the
        // network may do so, again for every new build of the tests.
        #[cfg(all(test, not(target_os = "linux")))]
        assert!(
            options.address.is_loopback(),
            "a test listens on loopback only"
        );
        let listener = match TcpListener::bind((options.address, options.port)) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                TcpListener::bind((options.address, 0))?
            }
            result => result?,
        };
        let shared = Arc::new(Shared {
            host,
            profile,
            catalogue: Arc::new(RemoteCatalogue::new(options.youtube)),
            episodes: Episodes::default(),
            player: Player::default(),
            joining: super::users::Joining::default(),
            session: Session::new(),
            port: listener.local_addr()?.port(),
            pairing: Mutex::default(),
            clock: options.clock,
            stopping: AtomicBool::new(false),
            connections: Mutex::default(),
        });
        let accepting = Arc::clone(&shared);
        let listener = std::thread::Builder::new()
            .name("okp-remote".to_owned())
            .spawn(move || accept(&listener, &accepting))?;
        Ok(Self {
            shared,
            listener: Some(listener),
        })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// The user closed the code on the player.
    pub fn cancel_pairing(&self, pairing_id: &str) {
        let now = self.shared.now();
        self.shared.pairing().cancel(pairing_id, now);
    }

    /// Stop listening and cut every connection. This does not wait for a
    /// request that is still asking a media server; dropping the server does.
    pub fn close(&mut self) {
        let Some(listener) = self.listener.take() else {
            return;
        };
        self.shared.stopping.store(true, Ordering::Release);
        // `accept` has no portable way out but a connection.
        while !listener.is_finished() {
            let own = SocketAddr::from((Ipv4Addr::LOCALHOST, self.shared.port));
            if TcpStream::connect_timeout(&own, Duration::from_millis(100)).is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = listener.join();
        let mut connections = self.shared.connections();
        for connection in connections.open.values() {
            let _ = connection.stream.shutdown(Shutdown::Both);
        }
        connections.leaving.clear();
        drop(connections);
        let shown = self.shared.pairing().clear();
        if let Some(id) = shown {
            self.shared.host.hide_pairing(&id);
        }
    }
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.close();
        let workers = std::mem::take(&mut self.shared.connections().workers);
        for worker in workers {
            let _ = worker.join();
        }
    }
}

/// Whether a connection that came in on this address of the computer gets an answer. The
/// listener is on every interface. A network whose address is not offered to phones, an
/// office VPN for one, gets none.
fn answers_on(own: io::Result<SocketAddr>, host: &dyn RemoteHost) -> bool {
    own.is_ok_and(|own| net::own_allowed(own.ip(), || host.addresses()))
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if shared.stopping() {
            return;
        }
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(_) => {
                // Out of descriptors, or the client is already gone.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if !net::peer_allowed(peer.ip()) || shared.host.private_session() {
            continue;
        }
        if !answers_on(stream.local_addr(), &*shared.host) {
            continue;
        }
        admit(stream, peer.ip(), shared);
    }
}

#[derive(Debug, PartialEq)]
enum Place {
    Free,
    /// Once this older connection is closed.
    InsteadOf(u64),
    None,
}

/// Whether a device gets one more connection, given the id, the peer and the
/// silence of the open ones.
fn place(open: &[(u64, IpAddr, bool)], known: &VecDeque<IpAddr>, peer: IpAddr) -> Place {
    let free = |yes| if yes { Place::Free } else { Place::None };
    let from_peer = open.iter().filter(|(_, from, _)| *from == peer).count();
    if known.contains(&peer) {
        return free(open.len() < MAX_CONNECTIONS && from_peer < MAX_PER_PEER);
    }
    let strangers = || open.iter().filter(|(_, from, _)| !known.contains(from));
    if from_peer >= MAX_PER_STRANGER || strangers().count() < MAX_STRANGERS {
        return free(from_peer < MAX_PER_STRANGER);
    }
    // This may be a paired phone at a new address, or after a restart. It asks at
    // once, so whoever has said nothing for longest makes room.
    strangers()
        .filter(|(_, _, silent)| *silent)
        .map(|(id, _, _)| *id)
        .min()
        .map_or(Place::None, Place::InsteadOf)
}

fn admit(mut stream: TcpStream, peer: IpAddr, shared: &Arc<Shared>) {
    let mut connections = shared.connections();
    connections.workers.retain(|worker| !worker.is_finished());
    let open: Vec<_> = connections
        .open
        .iter()
        .map(|(id, connection)| (*id, connection.peer, connection.silent))
        .collect();
    let place = place(&open, &connections.known, peer);
    let own = stream.try_clone().ok().filter(|_| place != Place::None);
    let Some(own) = own else {
        // Without a wait: this is the thread that accepts everyone else.
        drop(connections);
        http::write_and_leave(
            &mut stream,
            &ApiError::new(503, "busy", "The player is busy. Try again in a moment."),
        );
        see_off(stream, shared);
        return;
    };
    if let Place::InsteadOf(oldest) = place
        && let Some(oldest) = connections.open.remove(&oldest)
    {
        let _ = oldest.stream.shutdown(Shutdown::Both);
    }
    let id = connections.next;
    connections.next += 1;
    connections.open.insert(
        id,
        Connection {
            peer,
            stream: own,
            silent: true,
        },
    );
    let serving = Arc::clone(shared);
    let worker = std::thread::Builder::new()
        .name("okp-remote-request".to_owned())
        .spawn(move || {
            let _open = Open {
                shared: &serving,
                id,
            };
            serve(stream, id, peer, &serving);
        });
    match worker {
        Ok(worker) => connections.workers.push(worker),
        Err(_) => drop(connections.open.remove(&id)),
    }
}

/// Gives the place back, also when a request panics.
struct Open<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.shared.connections().open.remove(&self.id);
    }
}

fn serve(stream: TcpStream, id: u64, peer: IpAddr, shared: &Shared) {
    let identity = shared.profile.identity();
    let Some(mut channel) = Channel::accept(stream, identity, || shared.mute()) else {
        return;
    };
    let reply = match http::read(&mut channel) {
        Ok(request) => {
            match shared.connections().open.get_mut(&id) {
                Some(connection) => connection.silent = false,
                // Its place went to another device a moment ago.
                None => return,
            }
            let phone = api::phone(shared, &request);
            if matches!(phone, Ok(Some(_))) {
                shared.recognize(peer);
            }
            api::handle(shared, &request, phone)
        }
        Err(ReadError::Refused(error)) => Err(error),
        Err(ReadError::Gone) => return,
    };
    // A private session that began meanwhile must not leak what was asked.
    if !shared.mute() {
        channel.reply(&http::render(&reply));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn devices_without_a_token_cannot_keep_a_paired_phone_out() {
        let phone = IpAddr::from([192, 168, 4, 5]);
        let stranger = |n: u8| IpAddr::from([192, 168, 4, 100 + n]);
        let known = VecDeque::from([phone]);
        let mut open = Vec::new();
        // Strangers take all they can get, each and together.
        for n in 0..8 {
            while place(&open, &known, stranger(n)) == Place::Free {
                open.push((open.len() as u64, stranger(n), false));
            }
        }
        assert_eq!(open.len(), MAX_STRANGERS);
        let first = open.iter().filter(|(_, peer, _)| *peer == stranger(0));
        assert_eq!(first.count(), MAX_PER_STRANGER);
        while place(&open, &known, phone) == Place::Free {
            open.push((open.len() as u64, phone, true));
        }
        assert_eq!(open.len(), MAX_STRANGERS + MAX_PER_PEER);
        // Everyone is being answered, and a paired phone never makes room.
        assert_eq!(place(&open, &known, stranger(9)), Place::None);
    }

    #[test]
    fn only_an_address_the_player_offers_gets_an_answer() {
        let host = crate::remote::tests::Shell::default();
        let on = |own: &str, host: &dyn RemoteHost| {
            answers_on(Ok(SocketAddr::new(own.parse().unwrap(), 44650)), host)
        };
        for own in ["127.0.0.1", "::1", "192.168.7.9", "::ffff:192.168.7.9"] {
            assert!(on(own, &host), "{own}");
        }
        for own in ["192.168.4.5", "10.8.0.2", "2001:db8::1"] {
            assert!(!on(own, &host), "{own}");
        }
        // The host is asked for every connection: a network can come later.
        host.offer("192.168.4.5".parse().unwrap());
        assert!(on("192.168.4.5", &host));
        assert!(!on("10.8.0.2", &host));
        assert!(!answers_on(Err(io::ErrorKind::NotConnected.into()), &host));
    }

    #[test]
    fn silent_strangers_do_not_keep_a_new_address_out() {
        silent_strangers_make_room(|stream| stream);
    }

    #[test]
    fn a_handshake_does_not_make_a_silent_stranger_a_guest() {
        silent_strangers_make_room(|stream| {
            crate::remote::tests::secure::dial(stream).expect("a handshake")
        });
    }

    fn silent_strangers_make_room<T: std::io::Read + std::io::Write>(open: fn(TcpStream) -> T) {
        let directory = tempfile::tempdir().unwrap();
        let options = RemoteOptions {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            ..RemoteOptions::default()
        };
        let server = RemoteServer::start(
            Arc::new(crate::remote::tests::Shell::default()),
            Arc::new(RemoteProfile::open(directory.path()).unwrap()),
            options,
        )
        .unwrap();
        // Loopback has one address, so the peers are made up here.
        let meet = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let connect = |n: u8| {
            let phone = TcpStream::connect(meet.local_addr().unwrap()).unwrap();
            phone
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (stream, _) = meet.accept().unwrap();
            admit(stream, IpAddr::from([192, 168, 4, n]), &server.shared);
            let socket = phone.try_clone().unwrap();
            (open(phone), socket)
        };
        let mut held: Vec<_> = (0..16).map(|n| connect(n / 4)).collect();
        let (mut phone, _) = connect(9);
        phone
            .write_all(b"GET /v1/info HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut reply = String::new();
        phone.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert_eq!(
            held[0].1.read(&mut [0; 8]).unwrap(),
            0,
            "the oldest is closed"
        );
        held[1]
            .1
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        assert!(
            held[1].1.read(&mut [0; 8]).is_err(),
            "the next one is still open"
        );
    }

    fn serving() -> (
        RemoteServer,
        Arc<crate::remote::tests::Shell>,
        tempfile::TempDir,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let shell = Arc::new(crate::remote::tests::Shell::default());
        let options = RemoteOptions {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            ..RemoteOptions::default()
        };
        let profile = Arc::new(RemoteProfile::open(directory.path()).unwrap());
        let host = Arc::clone(&shell) as Arc<dyn RemoteHost>;
        let server = RemoteServer::start(host, profile, options).unwrap();
        (server, shell, directory)
    }

    /// The phone's end and the player's.
    fn meet() -> (TcpStream, TcpStream) {
        let meet = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let phone = TcpStream::connect(meet.local_addr().unwrap()).unwrap();
        phone
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (phone, meet.accept().unwrap().0)
    }

    /// A stranger whose request is there before the player looks at it.
    fn ask(server: &RemoteServer) -> TcpStream {
        let (mut phone, stream) = meet();
        phone.write_all(b"GET /v1").unwrap();
        stream.peek(&mut [0]).unwrap();
        admit(stream, IpAddr::from([192, 168, 4, 5]), &server.shared);
        phone
    }

    /// Refused, with an hour left, so that nothing but the case at hand ends it.
    fn leaving() -> (TcpStream, Leaving) {
        let (phone, stream) = meet();
        stream.set_nonblocking(true).unwrap();
        let until = Instant::now() + Duration::from_secs(3600);
        let bytes_left = LEAVING_BYTES;
        (
            phone,
            Leaving {
                stream,
                until,
                bytes_left,
            },
        )
    }

    fn soon(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_refused_phone_hears_that_the_player_is_busy() {
        let (server, _shell, _directory) = serving();
        let _held: Vec<_> = (0..MAX_PER_STRANGER).map(|_| ask(&server)).collect();
        for _ in 0..3 {
            let mut reply = String::new();
            let mut phone = ask(&server);
            phone.read_to_string(&mut reply).expect("no reset");
            assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
        }
        assert_eq!(server.shared.connections().open.len(), MAX_PER_STRANGER);
        soon("the refused ones are not closed", || {
            server.shared.connections().leaving.is_empty()
        });
    }

    #[test]
    fn a_refused_stranger_gets_no_more_time_by_sending_more() {
        let (mut phone, mut refused) = leaving();
        let start = Instant::now();
        refused.until = start + LEAVING_TIME;
        assert!(refused.stays(start));
        phone.write_all(b"a").unwrap();
        refused.stream.set_nonblocking(false).unwrap();
        refused.stream.peek(&mut [0]).unwrap();
        refused.stream.set_nonblocking(true).unwrap();
        // It is taken in time, and the time stays the same.
        assert!(refused.stays(start + LEAVING_TIME / 2));
        assert_eq!(refused.bytes_left, LEAVING_BYTES - 1);
        assert!(!refused.stays(start + LEAVING_TIME));
    }

    #[test]
    fn a_refused_stranger_cannot_send_more_than_one_request_holds() {
        let (mut phone, refused) = leaving();
        let sender = std::thread::spawn(move || {
            let _ = phone.write_all(&vec![b'a'; LEAVING_BYTES + 1]);
            phone
        });
        let refused = Mutex::new(refused);
        soon("it is still open", || {
            !refused.lock().unwrap().stays(Instant::now())
        });
        let _phone = sender.join().unwrap();
    }

    #[test]
    fn one_refused_too_many_is_closed_at_once_and_nobody_gets_another_place() {
        let (server, _shell, _directory) = serving();
        let _held: Vec<_> = (0..MAX_PER_STRANGER).map(|_| ask(&server)).collect();
        let (_phones, waiting): (Vec<_>, Vec<_>) = (0..MAX_LEAVING).map(|_| leaving()).unzip();
        server.shared.connections().leaving = waiting;
        let mut phone = ask(&server);
        // Either the answer and its end, or a reset, but not a wait.
        if let Err(error) = phone.read_to_end(&mut Vec::new()) {
            use io::ErrorKind::{ConnectionAborted, ConnectionReset};
            let reset = matches!(error.kind(), ConnectionReset | ConnectionAborted);
            assert!(reset, "{error:?}");
        }
        // Nobody keeps the player's end either, or sending would go on.
        soon("it is still open", || (&phone).write_all(b"a").is_err());
        let connections = server.shared.connections();
        assert_eq!(connections.leaving.len(), MAX_LEAVING);
        assert_eq!(connections.open.len(), MAX_PER_STRANGER);
    }

    #[test]
    fn closing_the_player_cuts_the_refused_too() {
        let (mut server, _shell, _directory) = serving();
        let (mut phone, refused) = leaving();
        server.shared.connections().leaving.push(refused);
        server.close();
        assert_eq!(phone.read(&mut [0; 8]).unwrap(), 0);
        assert!(server.shared.connections().leaving.is_empty());
    }

    #[test]
    fn a_private_session_cuts_the_refused_too() {
        let (server, shell, _directory) = serving();
        let (mut phone, refused) = leaving();
        server.shared.connections().leaving.push(refused);
        let shared = Arc::clone(&server.shared);
        std::thread::spawn(move || close_leaving(&shared));
        // Once it has taken something the thread runs, and only then the session begins.
        phone.write_all(b"a").unwrap();
        soon("nobody looks after it", || {
            server.shared.connections().leaving[0].bytes_left < LEAVING_BYTES
        });
        shell.private.store(true, Ordering::Release);
        assert_eq!(phone.read(&mut [0; 8]).unwrap(), 0);
        assert!(server.shared.connections().leaving.is_empty());
    }

    #[test]
    fn the_longest_silent_stranger_makes_room_for_a_new_address() {
        let stranger = |n: u8| IpAddr::from([192, 168, 4, 100 + n]);
        let known = VecDeque::new();
        // The first two connections have asked something, the others are silent.
        let mut open: Vec<_> = (0..16)
            .map(|id: u8| (u64::from(id), stranger(id / 4), id > 1))
            .collect();
        open.reverse();
        assert_eq!(place(&open, &known, stranger(9)), Place::InsteadOf(2));
        // One address gets no more than its own places that way.
        assert_eq!(place(&open, &known, stranger(3)), Place::None);
    }
}
