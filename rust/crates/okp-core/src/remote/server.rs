//! The listener: a few plain threads, bounded in number and in time.
use super::catalogue::RemoteCatalogue;
use super::http::{self, ApiError, ReadError};
use super::pairing::Pairing;
use super::player::Player;
use super::signed::Session;
use super::tls::Channel;
use super::{DEFAULT_PORT, RemoteHost, RemoteProfile, api, net};
use crate::youtube_browse::YoutubeBrowseClient;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io;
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
    pub(super) catalogue: RemoteCatalogue,
    pub(super) player: Player,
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
        self.player
            .state(&self.host.state(), &self.catalogue, self.now())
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
        let listener = match TcpListener::bind((options.address, options.port)) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                TcpListener::bind((options.address, 0))?
            }
            result => result?,
        };
        let shared = Arc::new(Shared {
            host,
            profile,
            catalogue: RemoteCatalogue::new(options.youtube),
            player: Player::default(),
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
        for connection in self.shared.connections().open.values() {
            let _ = connection.stream.shutdown(Shutdown::Both);
        }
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
        // The listener is on every interface. A network whose address is not
        // offered to phones, an office VPN for one, gets no answer either.
        if !stream
            .local_addr()
            .is_ok_and(|own| net::own_allowed(own.ip(), || shared.host.addresses()))
        {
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
        use std::io::Read;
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
