//! The listener: a few plain threads, bounded in number and in time.
use super::catalogue::RemoteCatalogue;
use super::http::{self, ApiError, ReadError};
use super::pairing::Pairing;
use super::player::Player;
use super::{DEFAULT_PORT, RemoteHost, RemoteProfile, api, net};
use crate::youtube_browse::YoutubeBrowseClient;
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 32;
/// One device cannot take every place.
const MAX_PER_PEER: usize = 16;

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
    pub(super) port: u16,
    pairing: Mutex<Pairing>,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
    stopping: AtomicBool,
    connections: Mutex<Connections>,
}

#[derive(Default)]
struct Connections {
    next: u64,
    open: HashMap<u64, (IpAddr, TcpStream)>,
    workers: Vec<JoinHandle<()>>,
}

impl Shared {
    pub(super) fn now(&self) -> Duration {
        (self.clock)()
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

    fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Running from `start` until `close` or drop.
pub struct RemoteServer {
    shared: Arc<Shared>,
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
        for (_, stream) in self.shared.connections().open.values() {
            let _ = stream.shutdown(Shutdown::Both);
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
        admit(stream, peer.ip(), shared);
    }
}

fn admit(mut stream: TcpStream, peer: IpAddr, shared: &Arc<Shared>) {
    let mut connections = shared.connections();
    connections.workers.retain(|worker| !worker.is_finished());
    let from_peer = connections
        .open
        .values()
        .filter(|(address, _)| *address == peer)
        .count();
    let full = connections.open.len() >= MAX_CONNECTIONS || from_peer >= MAX_PER_PEER;
    let Some(own) = stream.try_clone().ok().filter(|_| !full) else {
        // Without a wait: this is the thread that accepts everyone else.
        drop(connections);
        http::write_and_leave(
            &mut stream,
            &ApiError::new(503, "busy", "The player is busy. Try again in a moment."),
        );
        return;
    };
    let id = connections.next;
    connections.next += 1;
    connections.open.insert(id, (peer, own));
    let serving = Arc::clone(shared);
    let worker = std::thread::Builder::new()
        .name("okp-remote-request".to_owned())
        .spawn(move || {
            let _open = Open {
                shared: &serving,
                id,
            };
            serve(&mut stream, &serving);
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

fn serve(stream: &mut TcpStream, shared: &Shared) {
    let reply = match http::read(stream) {
        Ok(request) => api::handle(shared, &request),
        Err(ReadError::Refused(error)) => Err(error),
        Err(ReadError::Gone) => return,
    };
    // A private session that began meanwhile must not leak what was asked.
    if !shared.stopping() && !shared.host.private_session() {
        http::write(stream, &reply);
    }
}
