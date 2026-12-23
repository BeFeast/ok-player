//! Announces the server through the system's Avahi over D-Bus, so that phones
//! find it by itself. Without Avahi the server still runs and phones need the
//! address.
use futures_lite::{AsyncReadExt, StreamExt, future};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

const AVAHI: &str = "org.freedesktop.Avahi";
const SERVER: &str = "org.freedesktop.Avahi.Server";
const GROUP: &str = "org.freedesktop.Avahi.EntryGroup";
const COLLISION_ERROR: &str = "org.freedesktop.Avahi.CollisionError";
const ANY_INTERFACE: i32 = -1;
/// The server listens on IPv4 only.
const IPV4: i32 = 0;
const SERVER_RUNNING: i32 = 2;
const GROUP_ESTABLISHED: i32 = 2;
const GROUP_COLLISION: i32 = 3;
const GROUP_FAILURE: i32 = 4;
const MAX_NAMES: usize = 32;
const RECONNECT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Announcement {
    #[default]
    Starting,
    /// Under this name, which differs from the chosen one after a collision.
    Published(String),
    Unavailable,
}

#[derive(Clone)]
pub(crate) enum Bus {
    System,
    #[cfg(test)]
    Address(String),
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) name: String,
    pub(crate) port: u16,
    pub(crate) txt: Vec<String>,
}

/// Withdraws the announcement when dropped: Avahi removes what a client
/// published as soon as its connection closes.
pub(crate) struct Advertiser {
    status: Arc<Mutex<Announcement>>,
    _stop: UnixStream,
}

impl Advertiser {
    pub(crate) fn start(bus: Bus, service: Service) -> std::io::Result<Self> {
        let status = Arc::new(Mutex::new(Announcement::Starting));
        let (stop, stopped) = UnixStream::pair()?;
        let stopped = async_io::Async::new(stopped)?;
        let shown = Arc::clone(&status);
        std::thread::Builder::new()
            .name("okp-remote-avahi".to_owned())
            .spawn(move || {
                let mut stopped = stopped;
                async_io::block_on(future::or(
                    async {
                        // Ends when the other half is dropped.
                        let _ = stopped.read(&mut [0; 1]).await;
                    },
                    keep_published(&bus, &service, &shown),
                ));
            })?;
        Ok(Self {
            status,
            _stop: stop,
        })
    }

    pub(crate) fn status(&self) -> Announcement {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn show(status: &Mutex<Announcement>, value: Announcement) {
    *status.lock().unwrap_or_else(PoisonError::into_inner) = value;
}

async fn keep_published(bus: &Bus, service: &Service, status: &Mutex<Announcement>) {
    loop {
        if let Err(error) = follow_avahi(bus, service, status).await {
            eprintln!("Remote control is not announced: {error}");
        }
        show(status, Announcement::Unavailable);
        async_io::Timer::after(RECONNECT).await;
    }
}

enum Change {
    Owner(bool),
    Server(i32),
    Group(i32),
}

/// Publishes whenever Avahi is there, and again after it restarts. Returns
/// only when the bus itself fails.
async fn follow_avahi(
    bus: &Bus,
    service: &Service,
    status: &Mutex<Announcement>,
) -> zbus::Result<()> {
    let connection = match bus {
        Bus::System => Connection::system().await?,
        #[cfg(test)]
        Bus::Address(address) => {
            zbus::connection::Builder::address(address.as_str())?
                .build()
                .await?
        }
    };
    let names = zbus::fdo::DBusProxy::new(&connection).await?;
    let mut owners = names
        .receive_name_owner_changed_with_args(&[(0, AVAHI)])
        .await?;
    let server = Proxy::new(&connection, AVAHI, "/", SERVER).await?;
    let mut server_states = server.receive_signal("StateChanged").await?;
    // Asking first: a call would make D-Bus start a daemon the user keeps off.
    let mut present = names.name_has_owner(AVAHI.try_into()?).await?;
    loop {
        if !present {
            show(status, Announcement::Unavailable);
        }
        let mut group = None;
        if present {
            match Group::publish(&connection, &server, service).await {
                Ok(published) => {
                    group = Some(published);
                }
                Err(error) => {
                    eprintln!("Avahi did not take the remote control service: {error}");
                    show(status, Announcement::Unavailable);
                }
            }
        }
        loop {
            let change = future::or(
                future::or(
                    async {
                        let signal = owners.next().await?;
                        let arguments = signal.args().ok()?;
                        Some(Change::Owner(arguments.new_owner().is_some()))
                    },
                    async {
                        let signal = server_states.next().await?;
                        let (state, _): (i32, String) = signal.body().deserialize().ok()?;
                        Some(Change::Server(state))
                    },
                ),
                async {
                    match &mut group {
                        Some(group) => group.next_state().await.map(Change::Group),
                        None => future::pending().await,
                    }
                },
            )
            .await;
            match change {
                None => {
                    return Err(zbus::Error::InputOutput(Arc::new(
                        std::io::ErrorKind::ConnectionAborted.into(),
                    )));
                }
                Some(Change::Owner(now)) => {
                    present = now;
                    break;
                }
                // The host name changed or the daemon came up: entries are gone.
                Some(Change::Server(SERVER_RUNNING)) => break,
                Some(Change::Server(_)) => {}
                Some(Change::Group(state)) => {
                    let Some(current) = &mut group else { continue };
                    match state {
                        GROUP_ESTABLISHED => {
                            show(status, Announcement::Published(current.name.clone()));
                        }
                        GROUP_COLLISION => {
                            if let Err(error) = current.rename(&server, service).await {
                                eprintln!("Avahi found no free service name: {error}");
                                show(status, Announcement::Unavailable);
                            }
                        }
                        GROUP_FAILURE => show(status, Announcement::Unavailable),
                        _ => {}
                    }
                }
            }
        }
        if let Some(group) = group
            && present
        {
            let _ = group.proxy.call_method("Free", &()).await;
        }
    }
}

struct Group {
    proxy: Proxy<'static>,
    states: zbus::proxy::SignalStream<'static>,
    name: String,
}

impl Group {
    async fn publish(
        connection: &Connection,
        server: &Proxy<'_>,
        service: &Service,
    ) -> zbus::Result<Self> {
        let path: OwnedObjectPath = server.call("EntryGroupNew", &()).await?;
        let proxy = Proxy::new(connection, AVAHI, path, GROUP).await?;
        // Before anything is added, so that no answer is missed.
        let states = proxy.receive_signal("StateChanged").await?;
        let mut group = Self {
            proxy,
            states,
            name: service.name.clone(),
        };
        group.add(server, service).await?;
        Ok(group)
    }

    /// Another device on the network answered to the same name.
    async fn rename(&mut self, server: &Proxy<'_>, service: &Service) -> zbus::Result<()> {
        self.proxy.call_method("Reset", &()).await?;
        self.name = server
            .call("GetAlternativeServiceName", &(self.name.as_str(),))
            .await?;
        self.add(server, service).await
    }

    async fn add(&mut self, server: &Proxy<'_>, service: &Service) -> zbus::Result<()> {
        let txt: Vec<&[u8]> = service.txt.iter().map(String::as_bytes).collect();
        for _ in 0..MAX_NAMES {
            let added = self
                .proxy
                .call_method(
                    "AddService",
                    &(
                        ANY_INTERFACE,
                        IPV4,
                        0_u32,
                        self.name.as_str(),
                        okp_core::remote::SERVICE_TYPE,
                        "",
                        "",
                        service.port,
                        &txt,
                    ),
                )
                .await;
            match added {
                Ok(_) => {
                    self.proxy.call_method("Commit", &()).await?;
                    return Ok(());
                }
                // This computer already has a service of that name.
                Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == COLLISION_ERROR => {
                    self.name = server
                        .call("GetAlternativeServiceName", &(self.name.as_str(),))
                        .await?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(zbus::Error::Failure("every name is taken".to_owned()))
    }

    async fn next_state(&mut self) -> Option<i32> {
        let signal = self.states.next().await?;
        let (state, _): (i32, String) = signal.body().deserialize().ok()?;
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_reveal::test_bus::PrivateBus;
    use std::time::Instant;

    type Added = (String, u16, Vec<String>);

    #[derive(Default)]
    struct Daemon {
        /// Names something on this computer already uses.
        local: Vec<String>,
        /// Names another device on the network answers to.
        remote: Vec<String>,
        published: Arc<Mutex<Vec<Added>>>,
    }

    struct MockServer {
        daemon: Arc<Daemon>,
        groups: u32,
    }

    #[zbus::interface(name = "org.freedesktop.Avahi.Server")]
    impl MockServer {
        async fn entry_group_new(
            &mut self,
            #[zbus(object_server)] objects: &zbus::ObjectServer,
        ) -> OwnedObjectPath {
            self.groups += 1;
            let path = format!("/Client0/EntryGroup{}", self.groups);
            let group = MockGroup {
                daemon: Arc::clone(&self.daemon),
                added: None,
            };
            objects.at(path.as_str(), group).await.unwrap();
            path.try_into().unwrap()
        }

        fn get_alternative_service_name(&self, name: &str) -> String {
            format!("{name} #2")
        }

        #[zbus(signal)]
        async fn state_changed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            state: i32,
            error: &str,
        ) -> zbus::Result<()>;
    }

    struct MockGroup {
        daemon: Arc<Daemon>,
        added: Option<Added>,
    }

    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.freedesktop.Avahi")]
    enum MockError {
        #[zbus(error)]
        ZBus(zbus::Error),
        CollisionError(String),
    }

    #[zbus::interface(name = "org.freedesktop.Avahi.EntryGroup")]
    impl MockGroup {
        #[allow(clippy::too_many_arguments)]
        fn add_service(
            &mut self,
            interface: i32,
            protocol: i32,
            _flags: u32,
            name: String,
            kind: String,
            _domain: String,
            _host: String,
            port: u16,
            txt: Vec<Vec<u8>>,
        ) -> Result<(), MockError> {
            assert_eq!((interface, protocol), (-1, 0));
            assert_eq!(kind, "_okplayer._tcp");
            if self.daemon.local.contains(&name) {
                return Err(MockError::CollisionError("Local name collision".into()));
            }
            let txt = txt
                .into_iter()
                .map(|entry| String::from_utf8(entry).unwrap())
                .collect();
            self.added = Some((name, port, txt));
            Ok(())
        }

        async fn commit(
            &mut self,
            #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
        ) {
            let added = self.added.clone().unwrap();
            let state = if self.daemon.remote.contains(&added.0) {
                GROUP_COLLISION
            } else {
                self.daemon.published.lock().unwrap().push(added);
                GROUP_ESTABLISHED
            };
            Self::state_changed(&emitter, state, "").await.unwrap();
        }

        fn reset(&mut self) {
            self.added = None;
        }

        fn free(&self) {}

        #[zbus(signal)]
        async fn state_changed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            state: i32,
            error: &str,
        ) -> zbus::Result<()>;
    }

    fn run_daemon(bus: &PrivateBus, daemon: Daemon) -> Connection {
        let server = MockServer {
            daemon: Arc::new(daemon),
            groups: 0,
        };
        zbus::block_on(async {
            zbus::connection::Builder::address(bus.address.as_str())?
                .serve_at("/", server)?
                .name(AVAHI)?
                .build()
                .await
        })
        .unwrap()
    }

    fn advertise(bus: &PrivateBus) -> Advertiser {
        Advertiser::start(
            Bus::Address(bus.address.clone()),
            Service {
                name: "Desk".into(),
                port: 44650,
                txt: vec!["v=1".into(), "id=x".into()],
            },
        )
        .unwrap()
    }

    fn wait_for(advertiser: &Advertiser, expected: &Announcement) {
        let end = Instant::now() + Duration::from_secs(10);
        while advertiser.status() != *expected {
            assert!(
                Instant::now() < end,
                "expected {expected:?}, is {:?}",
                advertiser.status()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_service_is_published_and_comes_back_after_an_avahi_restart() {
        let bus = PrivateBus::start();
        let advertiser = advertise(&bus);
        wait_for(&advertiser, &Announcement::Unavailable);
        let published = Arc::default();
        for _ in 0..2 {
            let daemon = run_daemon(
                &bus,
                Daemon {
                    published: Arc::clone(&published),
                    ..Daemon::default()
                },
            );
            wait_for(&advertiser, &Announcement::Published("Desk".into()));
            zbus::block_on(daemon.close()).unwrap();
            wait_for(&advertiser, &Announcement::Unavailable);
        }
        let expected = ("Desk".to_owned(), 44650, vec!["v=1".into(), "id=x".into()]);
        assert_eq!(*published.lock().unwrap(), [expected.clone(), expected]);
    }

    #[test]
    fn a_name_taken_here_or_on_the_network_gets_a_number() {
        let bus = PrivateBus::start();
        let _daemon = run_daemon(
            &bus,
            Daemon {
                local: vec!["Desk".into()],
                remote: vec!["Desk #2".into()],
                ..Daemon::default()
            },
        );
        let advertiser = advertise(&bus);
        wait_for(&advertiser, &Announcement::Published("Desk #2 #2".into()));
    }
}
