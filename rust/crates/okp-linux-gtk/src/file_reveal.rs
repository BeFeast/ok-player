use std::cell::Cell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use futures_lite::StreamExt;
use gtk::prelude::FileExt;

/// The interface the exact reveal calls, and the bus name that owns it.
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";

/// How long the exact reveal waits for a running file manager to answer `ShowItems`.
///
/// A running file manager that is slow to answer already has the request, so running out of
/// this does not fall back to the portal: on GNOME and KDE the portal's `OpenDirectory` calls the
/// same `FileManager1`, and asking again opens the window twice (#1033).
const EXACT_REVEAL_ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the exact reveal waits when the file manager has to be started for it.
///
/// A cold start under load can take several seconds. One that does not finish in this time is
/// treated as a file manager that will not come, and the reveal falls back to the portal.
const EXACT_REVEAL_ACTIVATION_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the whole desktop-portal exchange may take.
///
/// `OpenDirectory` answers asynchronously through the request's `Response` signal. Waiting for that
/// is what makes the portal route honest: without it a rejection would be reported as success and
/// the containing-folder fallback would never run. Connecting, the method call, and the response
/// can each stall on a degraded portal, so the deadline covers all of them — otherwise the click
/// would strand with no feedback and no fallback.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(10);

/// How many reveal workers may be alive at once.
///
/// A worker can live for the exact reveal's activation wait plus the whole portal deadline while
/// holding a session-bus connection and an open descriptor on the media file. Once a newer toast
/// invalidates it nothing joins it, so repeated clicks on a desktop whose portal never answers
/// would otherwise pile up threads, connections and descriptors (#658). Past this bound a new
/// request is refused instead of starting another worker.
pub(crate) const MAX_IN_FLIGHT_REVEALS: usize = 2;

/// Serial for the portal `handle_token`, which must be unique per request.
static PORTAL_REQUEST_SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileRevealOutcome {
    /// `org.freedesktop.FileManager1.ShowItems` selected the file itself.
    ExactFile,
    /// The desktop portal opened the directory containing the file.
    PortalDirectory,
    /// The default handler opened the containing directory.
    ContainingFolder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileRevealError {
    MissingFile,
    MissingParent,
    LaunchFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileRevealPurpose {
    Screenshot,
    MediaLocation,
}

/// Identifies one reveal request.
///
/// A reveal runs off the main context, so its result can arrive after the user has started a newer
/// reveal or after a newer toast has replaced the one they acted on. Results carry the request they
/// belong to and are discarded unless that request is still the one being awaited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileRevealTicket {
    id: u64,
    purpose: FileRevealPurpose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileRevealJobResult {
    ticket: FileRevealTicket,
    pub result: Result<FileRevealOutcome, FileRevealError>,
}

impl FileRevealJobResult {
    pub(crate) fn purpose(&self) -> FileRevealPurpose {
        self.ticket.purpose
    }
}

pub(crate) trait FileRevealLauncher {
    /// Select the file itself through the session-bus file manager interface.
    fn reveal_exact(&self, path: &Path) -> Result<(), String>;
    /// Open the file's directory through `xdg-desktop-portal`.
    fn reveal_via_portal(&self, path: &Path) -> Result<(), String>;
    /// Open a directory with the desktop default handler.
    fn open_folder(&self, path: &Path) -> Result<(), String>;
}

/// The real desktop launcher: `FileManager1` and the portal on a D-Bus bus, then the default
/// directory handler.
///
/// The bus is the user's session bus. Tests point it at a private bus whose file manager and
/// portal record what the player asked for, so the exact D-Bus calls the shipped launcher makes
/// are what the tests assert, without touching the desktop of the machine running them.
#[derive(Debug, Clone)]
pub(crate) struct DesktopFileRevealLauncher {
    bus_address: Option<String>,
    answer_timeout: Duration,
    activation_timeout: Duration,
}

impl Default for DesktopFileRevealLauncher {
    fn default() -> Self {
        Self {
            bus_address: None,
            answer_timeout: EXACT_REVEAL_ANSWER_TIMEOUT,
            activation_timeout: EXACT_REVEAL_ACTIVATION_TIMEOUT,
        }
    }
}

impl DesktopFileRevealLauncher {
    #[cfg(test)]
    pub(crate) fn on_bus(address: impl Into<String>) -> Self {
        Self {
            bus_address: Some(address.into()),
            ..Self::default()
        }
    }

    /// Shorter waits, so a test of a file manager that never starts does not take ten seconds.
    #[cfg(test)]
    pub(crate) fn with_timeouts(mut self, answer: Duration, activation: Duration) -> Self {
        self.answer_timeout = answer;
        self.activation_timeout = activation;
        self
    }

    /// `ShowItems` on the file manager. Running out of time counts as delivered when a file
    /// manager was already running (it has the request and will show the file), and as a failure
    /// when it had to be started and did not come up (the portal fallback runs).
    async fn show_items(&self, uri: String) -> Result<(), String> {
        let connection = self.connection().await.map_err(|error| error.to_string())?;
        let running = match zbus::fdo::DBusProxy::new(&connection).await {
            Ok(bus) => match zbus::names::BusName::try_from(FILE_MANAGER) {
                Ok(name) => bus.name_has_owner(name).await.unwrap_or(false),
                Err(_) => false,
            },
            Err(_) => false,
        };
        let proxy = zbus::Proxy::new(
            &connection,
            FILE_MANAGER,
            "/org/freedesktop/FileManager1",
            FILE_MANAGER,
        )
        .await
        .map_err(|error| error.to_string())?;
        let deadline = if running {
            self.answer_timeout
        } else {
            self.activation_timeout
        };
        let answered = futures_lite::future::or(
            async {
                Some(
                    proxy
                        .call::<_, _, ()>("ShowItems", &(vec![uri], ""))
                        .await
                        .map_err(|error| error.to_string()),
                )
            },
            async {
                async_io::Timer::after(deadline).await;
                None
            },
        )
        .await;
        match answered {
            Some(result) => result,
            // A running file manager has the request; asking the portal would ask it again.
            None if running => Ok(()),
            None => Err("the file manager did not start in time".to_owned()),
        }
    }

    async fn connection(&self) -> zbus::Result<zbus::Connection> {
        let builder = match &self.bus_address {
            Some(address) => zbus::connection::Builder::address(address.as_str())?,
            None => zbus::connection::Builder::session()?,
        };
        builder.build().await
    }
}

/// Percent-encoded `file://` URI for a local path.
///
/// Paths with spaces, non-ASCII characters, or non-UTF-8 bytes are routine on Linux, and every
/// launcher below hands the location to another process as a URI.
pub(crate) fn file_uri(path: &Path) -> String {
    gtk::gio::File::for_path(path).uri().to_string()
}

/// Opens `path` for the portal without ever blocking on a peer.
///
/// The reveal target is whatever the user pointed the player at. A FIFO or a device node opened
/// the ordinary way waits for the other end, and that wait happens before the portal deadline
/// starts, so it would strand the click with no feedback and no folder fallback.
pub(crate) fn open_for_portal(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// Runs `work`, giving up with an error once `deadline` elapses.
async fn with_deadline<T>(
    deadline: Duration,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    futures_lite::future::or(work, async move {
        async_io::Timer::after(deadline).await;
        Err("the portal did not answer the reveal request".to_owned())
    })
    .await
}

/// Object path the portal will answer on, derived from our unique name and `token`.
///
/// Deriving it lets the response be subscribed to before the method call, so an immediate answer
/// cannot be missed.
fn portal_request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{sender}/{token}")
}

/// The complete `OpenDirectory` exchange with the desktop portal on `connection`.
///
/// Subscribes to the request's `Response` signal before the method call so an immediate answer
/// cannot be missed, then treats anything but response code `0` on the derived handle as an error.
/// Takes the connection instead of building one so tests can drive the exchange against a mock
/// portal on a private bus; the caller owns the session connect and the deadline.
async fn portal_open_directory(connection: &zbus::Connection, file: &File) -> Result<(), String> {
    let unique_name = connection
        .unique_name()
        .ok_or_else(|| "the session bus assigned no unique name".to_owned())?
        .to_string();
    let token = format!(
        "okplayer_{}_{}",
        std::process::id(),
        PORTAL_REQUEST_SERIAL.fetch_add(1, Ordering::Relaxed)
    );

    let request_path = portal_request_path(&unique_name, &token);
    let request = zbus::Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.clone(),
        "org.freedesktop.portal.Request",
    )
    .await
    .map_err(|error| error.to_string())?;
    let mut responses = request
        .receive_signal("Response")
        .await
        .map_err(|error| error.to_string())?;

    let open_uri = zbus::Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.OpenURI",
    )
    .await
    .map_err(|error| error.to_string())?;
    let mut options = HashMap::new();
    options.insert("handle_token", zbus::zvariant::Value::from(token.as_str()));
    let handle: zbus::zvariant::OwnedObjectPath = open_uri
        .call(
            "OpenDirectory",
            &("", zbus::zvariant::Fd::from(file.as_fd()), options),
        )
        .await
        .map_err(|error| error.to_string())?;
    if handle.as_str() != request_path {
        // A portal that ignored `handle_token` will answer somewhere we are not
        // listening. Give up now instead of stalling until the timeout.
        return Err(format!(
            "the portal answers on {handle} instead of the requested handle"
        ));
    }

    let response = responses
        .next()
        .await
        .ok_or_else(|| "the portal closed the reveal request".to_owned())?;

    let (code, _details): (u32, HashMap<String, zbus::zvariant::OwnedValue>) = response
        .body()
        .deserialize()
        .map_err(|error| error.to_string())?;
    if code == 0 {
        Ok(())
    } else {
        Err(format!("the portal refused the reveal request: {code}"))
    }
}

impl FileRevealLauncher for DesktopFileRevealLauncher {
    fn reveal_exact(&self, path: &Path) -> Result<(), String> {
        zbus::block_on(self.show_items(file_uri(path)))
    }

    fn reveal_via_portal(&self, path: &Path) -> Result<(), String> {
        // `org.freedesktop.FileManager1` is not activatable on every desktop, while
        // `xdg-desktop-portal` usually is. `OpenDirectory` takes the file itself and opens the
        // directory that contains it, highlighting the file where the backend supports it.
        let file = open_for_portal(path).map_err(|error| error.to_string())?;
        zbus::block_on(with_deadline(PORTAL_TIMEOUT, async {
            let connection = self.connection().await.map_err(|error| error.to_string())?;
            portal_open_directory(&connection, &file).await
        }))
    }

    fn open_folder(&self, path: &Path) -> Result<(), String> {
        let uri = file_uri(path);
        gtk::gio::AppInfo::launch_default_for_uri(uri.as_str(), None::<&gtk::gio::AppLaunchContext>)
            .map_err(|error| error.to_string())
    }
}

pub(crate) fn reveal_file_with(
    path: &Path,
    launcher: &impl FileRevealLauncher,
) -> Result<FileRevealOutcome, FileRevealError> {
    match path.try_exists() {
        Ok(true) => {}
        Ok(false) | Err(_) => return Err(FileRevealError::MissingFile),
    }

    if launcher.reveal_exact(path).is_ok() {
        return Ok(FileRevealOutcome::ExactFile);
    }

    if launcher.reveal_via_portal(path).is_ok() {
        return Ok(FileRevealOutcome::PortalDirectory);
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(FileRevealError::MissingParent)?;
    launcher
        .open_folder(parent)
        .map(|()| FileRevealOutcome::ContainingFolder)
        .map_err(|_| FileRevealError::LaunchFailed)
}

#[derive(Debug)]
pub(crate) struct FileRevealJobs {
    sender: mpsc::Sender<FileRevealJobResult>,
    receiver: mpsc::Receiver<FileRevealJobResult>,
    next_id: Cell<u64>,
    awaited: Cell<Option<u64>>,
    in_flight: Arc<AtomicUsize>,
    launcher: DesktopFileRevealLauncher,
}

/// Counts one live reveal worker; dropping it, also on unwind, releases the slot.
struct InFlightSlot(Arc<AtomicUsize>);

impl InFlightSlot {
    fn acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                (live < MAX_IN_FLIGHT_REVEALS).then_some(live + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(counter)))
    }
}

impl Drop for InFlightSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Default for FileRevealJobs {
    fn default() -> Self {
        Self::with_launcher(DesktopFileRevealLauncher::default())
    }
}

impl FileRevealJobs {
    /// Reveals requested through [`FileRevealJobs::request`] go through `launcher`.
    pub(crate) fn with_launcher(launcher: DesktopFileRevealLauncher) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver,
            next_id: Cell::new(0),
            awaited: Cell::new(None),
            in_flight: Arc::new(AtomicUsize::new(0)),
            launcher,
        }
    }

    /// Starts a reveal through the desktop launcher. Returns `false` when
    /// [`MAX_IN_FLIGHT_REVEALS`] workers are still alive and the request was refused.
    pub(crate) fn request(&self, path: PathBuf, purpose: FileRevealPurpose) -> bool {
        self.request_with(path, purpose, self.launcher.clone())
            .is_some()
    }

    /// Starts a reveal on a worker thread and returns its join handle, or `None` when
    /// [`MAX_IN_FLIGHT_REVEALS`] workers are still alive.
    ///
    /// Starting a reveal also makes it the only one whose result will be delivered: whichever
    /// action the user took last owns the feedback, and anything still in flight from before is
    /// dropped. A refused request changes nothing: the reveal already awaited stays awaited.
    /// The handle lets tests order a slow reveal against a newer one deterministically; the
    /// player drops it, collects results through [`FileRevealJobs::drain`], and relies on the
    /// in-flight bound rather than on joining to keep detached workers finite.
    pub(crate) fn request_with<L>(
        &self,
        path: PathBuf,
        purpose: FileRevealPurpose,
        launcher: L,
    ) -> Option<thread::JoinHandle<()>>
    where
        L: FileRevealLauncher + Send + 'static,
    {
        let slot = InFlightSlot::acquire(&self.in_flight)?;
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        self.awaited.set(Some(id));
        let ticket = FileRevealTicket { id, purpose };
        let sender = self.sender.clone();
        Some(thread::spawn(move || {
            let _slot = slot;
            let result = reveal_file_with(&path, &launcher);
            let _ = sender.send(FileRevealJobResult { ticket, result });
        }))
    }

    /// Whether a reveal the user is waiting on has not reported back yet.
    ///
    /// The toast that offered the reveal stays up while this holds, so feedback never arrives
    /// after the surface the user clicked has gone (#658).
    pub(crate) fn is_awaiting(&self) -> bool {
        self.awaited.get().is_some()
    }

    /// Reveal workers currently alive, awaited or not.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Drops every in-flight reveal, because the toast that would show its feedback is gone.
    pub(crate) fn invalidate(&self) {
        self.awaited.set(None);
    }

    pub(crate) fn drain(&self) -> Vec<FileRevealJobResult> {
        let awaited = self.awaited.get();
        let delivered: Vec<FileRevealJobResult> = self
            .receiver
            .try_iter()
            .filter(|job| Some(job.ticket.id) == awaited)
            .collect();
        if !delivered.is_empty() {
            self.awaited.set(None);
        }
        delivered
    }
}

/// A private D-Bus with a recording file manager and portal, for tests of the real launcher.
#[cfg(test)]
pub(crate) mod test_bus {
    use super::*;
    use std::io::BufRead;
    use std::os::fd::AsRawFd;
    use std::sync::{Arc, Mutex};

    /// A private session bus for the reveal tests, reaped when the test ends.
    ///
    /// Only what a test serves exists on it: the host's activatable services are not, so a
    /// missing file manager fails at once instead of starting whatever this machine has installed.
    pub(crate) struct PrivateBus {
        daemon: std::process::Child,
        pub(crate) address: String,
        _config: tempfile::TempDir,
    }

    impl PrivateBus {
        pub(crate) fn start() -> Self {
            Self::with_activatable(&[])
        }

        /// A bus that can activate `name` by running `exec`.
        pub(crate) fn with_activatable(services: &[(&str, &str)]) -> Self {
            // dbus-daemon resolves each client's uid to a user and drops the connection when the
            // uid has no passwd entry, which zbus reports only as a BrokenPipe while connecting.
            // That happens in a container run as a host uid (`docker run -u`) without the host's
            // /etc/passwd and /etc/group mounted; say so instead of failing every bus test opaquely.
            // SAFETY: getpwuid only reads the user database; the result is just checked for null.
            let uid = unsafe { libc::getuid() };
            assert!(
                !unsafe { libc::getpwuid(uid) }.is_null(),
                "uid {uid} has no passwd entry, so dbus-daemon will refuse the connection; \
                 run the D-Bus tests as a known user (in a container, mount /etc/passwd and \
                 /etc/group read-only)"
            );
            let config = tempfile::tempdir().expect("private bus configuration directory");
            let services_dir = config.path().join("services");
            std::fs::create_dir(&services_dir).expect("private bus service directory");
            for (name, exec) in services {
                std::fs::write(
                    services_dir.join(format!("{name}.service")),
                    format!("[D-BUS Service]\nName={name}\nExec={exec}\n"),
                )
                .expect("private bus service file");
            }
            let config_file = config.path().join("bus.conf");
            std::fs::write(
                &config_file,
                format!(
                    "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                     \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                     <busconfig><type>session</type>\
                     <listen>unix:dir={}</listen>\
                     <servicedir>{}</servicedir>\
                     <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
                     <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n",
                    config.path().display(),
                    services_dir.display()
                ),
            )
            .expect("private bus configuration");
            let mut daemon = std::process::Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config_file.display()))
                .args(["--print-address=1", "--nofork"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("the portal exchange tests need dbus-daemon");
            let stdout = daemon.stdout.take().expect("dbus-daemon address pipe");
            let mut address = String::new();
            std::io::BufReader::new(stdout)
                .read_line(&mut address)
                .expect("dbus-daemon must print its address");
            Self {
                daemon,
                address: address.trim().to_owned(),
                _config: config,
            }
        }

        pub(crate) fn connect(&self) -> zbus::Connection {
            zbus::block_on(async {
                zbus::connection::Builder::address(self.address.as_str())?
                    .build()
                    .await
            })
            .expect("private bus connection")
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    #[derive(Clone, Copy)]
    pub(crate) enum MockPortalAnswer {
        /// Answer on the request path derived from the caller and its `handle_token`.
        Respond(u32),
        /// Return a handle the caller never subscribed to and stay silent, like a
        /// portal that ignores `handle_token`.
        AnswerElsewhere,
    }

    #[derive(Debug)]
    pub(crate) struct SeenOpenDirectory {
        pub(crate) parent_window: String,
        pub(crate) fd_is_open: bool,
        pub(crate) handle_token: Option<String>,
    }

    struct MockPortal {
        answer: MockPortalAnswer,
        calls: Arc<Mutex<Vec<SeenOpenDirectory>>>,
    }

    #[zbus::interface(name = "org.freedesktop.portal.OpenURI")]
    impl MockPortal {
        async fn open_directory(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] connection: &zbus::Connection,
            parent_window: String,
            fd: zbus::zvariant::Fd<'_>,
            options: HashMap<String, zbus::zvariant::OwnedValue>,
        ) -> zbus::fdo::Result<zbus::zvariant::OwnedObjectPath> {
            let sender = header
                .sender()
                .expect("portal method calls carry a sender")
                .to_string();
            let handle_token = options
                .get("handle_token")
                .and_then(|value| value.downcast_ref::<zbus::zvariant::Str<'_>>().ok())
                .map(|token| token.to_string());
            let fd_is_open = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } != -1;
            self.calls
                .lock()
                .expect("mock portal call log")
                .push(SeenOpenDirectory {
                    parent_window,
                    fd_is_open,
                    handle_token: handle_token.clone(),
                });

            let request_path = match self.answer {
                MockPortalAnswer::AnswerElsewhere => {
                    "/org/freedesktop/portal/desktop/request/elsewhere/nothing".to_owned()
                }
                MockPortalAnswer::Respond(code) => {
                    let path = portal_request_path(
                        &sender,
                        handle_token.as_deref().unwrap_or("missing-token"),
                    );
                    connection
                        .emit_signal(
                            Some(sender.as_str()),
                            path.as_str(),
                            "org.freedesktop.portal.Request",
                            "Response",
                            &(code, HashMap::<String, zbus::zvariant::Value<'_>>::new()),
                        )
                        .await
                        .expect("the mock portal answers on the derived request path");
                    path
                }
            };

            Ok(zbus::zvariant::OwnedObjectPath::try_from(request_path)
                .expect("request object path"))
        }
    }

    pub(crate) fn serve_mock_portal(
        bus: &PrivateBus,
        answer: MockPortalAnswer,
    ) -> (zbus::Connection, Arc<Mutex<Vec<SeenOpenDirectory>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let portal = MockPortal {
            answer,
            calls: Arc::clone(&calls),
        };
        let connection = zbus::block_on(async {
            zbus::connection::Builder::address(bus.address.as_str())?
                .name("org.freedesktop.portal.Desktop")?
                .serve_at("/org/freedesktop/portal/desktop", portal)?
                .build()
                .await
        })
        .expect("mock portal connection");
        (connection, calls)
    }

    /// `(uris, startup_id)` of every `ShowItems` call the mock file manager received.
    pub(crate) type ShowItemsLog = Arc<Mutex<Vec<(Vec<String>, String)>>>;

    /// A `org.freedesktop.FileManager1` that records every `ShowItems` call and answers after
    /// `delay` (a file manager that is busy).
    pub(crate) struct MockFileManager {
        calls: ShowItemsLog,
        delay: std::time::Duration,
    }

    #[zbus::interface(name = "org.freedesktop.FileManager1")]
    impl MockFileManager {
        async fn show_items(&self, uris: Vec<String>, startup_id: String) {
            self.calls
                .lock()
                .expect("mock file manager call log")
                .push((uris, startup_id));
            if !self.delay.is_zero() {
                async_io::Timer::after(self.delay).await;
            }
        }
    }

    /// Claims `org.freedesktop.FileManager1` on `bus`; keep the connection alive while the file
    /// manager should answer. The call log holds `(uris, startup_id)` per `ShowItems`.
    pub(crate) fn serve_mock_file_manager(bus: &PrivateBus) -> (zbus::Connection, ShowItemsLog) {
        serve_slow_mock_file_manager(bus, std::time::Duration::ZERO)
    }

    /// [`serve_mock_file_manager`], answering each `ShowItems` only after `delay`.
    pub(crate) fn serve_slow_mock_file_manager(
        bus: &PrivateBus,
        delay: std::time::Duration,
    ) -> (zbus::Connection, ShowItemsLog) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let manager = MockFileManager {
            calls: Arc::clone(&calls),
            delay,
        };
        let connection = zbus::block_on(async {
            zbus::connection::Builder::address(bus.address.as_str())?
                .name("org.freedesktop.FileManager1")?
                .serve_at("/org/freedesktop/FileManager1", manager)?
                .build()
                .await
        })
        .expect("mock file manager connection");
        (connection, calls)
    }
}

#[cfg(test)]
mod tests {
    use super::test_bus::*;
    use super::*;
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::sync::Mutex;

    #[derive(Debug)]
    struct FakeLauncher {
        exact_result: Result<(), String>,
        portal_result: Result<(), String>,
        folder_result: Result<(), String>,
        exact_paths: RefCell<Vec<PathBuf>>,
        portal_paths: RefCell<Vec<PathBuf>>,
        folder_paths: RefCell<Vec<PathBuf>>,
    }

    impl Default for FakeLauncher {
        fn default() -> Self {
            Self {
                exact_result: Ok(()),
                portal_result: Ok(()),
                folder_result: Ok(()),
                exact_paths: RefCell::new(Vec::new()),
                portal_paths: RefCell::new(Vec::new()),
                folder_paths: RefCell::new(Vec::new()),
            }
        }
    }

    impl FileRevealLauncher for FakeLauncher {
        fn reveal_exact(&self, path: &Path) -> Result<(), String> {
            self.exact_paths.borrow_mut().push(path.to_owned());
            self.exact_result.clone()
        }

        fn reveal_via_portal(&self, path: &Path) -> Result<(), String> {
            self.portal_paths.borrow_mut().push(path.to_owned());
            self.portal_result.clone()
        }

        fn open_folder(&self, path: &Path) -> Result<(), String> {
            self.folder_paths.borrow_mut().push(path.to_owned());
            self.folder_result.clone()
        }
    }

    /// A launcher that succeeds only once the test releases it.
    struct GatedLauncher {
        gate: Mutex<mpsc::Receiver<()>>,
    }

    impl FileRevealLauncher for GatedLauncher {
        fn reveal_exact(&self, _path: &Path) -> Result<(), String> {
            let _ = self.gate.lock().expect("reveal gate").recv();
            Ok(())
        }

        fn reveal_via_portal(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }

        fn open_folder(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    struct ImmediateLauncher;

    impl FileRevealLauncher for ImmediateLauncher {
        fn reveal_exact(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }

        fn reveal_via_portal(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }

        fn open_folder(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    fn existing_file(name: impl AsRef<Path>) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("temporary reveal directory");
        let path = directory.path().join(name);
        fs::write(&path, b"frame").expect("test screenshot");
        (directory, path)
    }

    fn gated() -> (mpsc::Sender<()>, GatedLauncher) {
        let (release, gate) = mpsc::channel();
        (
            release,
            GatedLauncher {
                gate: Mutex::new(gate),
            },
        )
    }

    #[test]
    fn exact_reveal_stops_before_the_portal_and_folder_fallbacks() {
        let (_directory, path) = existing_file("frame.png");
        let launcher = FakeLauncher::default();

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Ok(FileRevealOutcome::ExactFile)
        );
        assert_eq!(launcher.exact_paths.borrow().as_slice(), [path]);
        assert!(launcher.portal_paths.borrow().is_empty());
        assert!(launcher.folder_paths.borrow().is_empty());
    }

    #[test]
    fn an_unactivatable_file_manager_falls_back_to_the_desktop_portal() {
        let (_directory, path) = existing_file("frame.png");
        let launcher = FakeLauncher {
            exact_result: Err("not activatable".to_owned()),
            ..FakeLauncher::default()
        };

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Ok(FileRevealOutcome::PortalDirectory)
        );
        assert_eq!(
            launcher.portal_paths.borrow().as_slice(),
            std::slice::from_ref(&path)
        );
        assert!(
            launcher.folder_paths.borrow().is_empty(),
            "a successful portal reveal must not also open the containing folder"
        );
    }

    #[test]
    fn a_refused_portal_request_still_opens_the_containing_folder() {
        let (_directory, path) = existing_file("frame.png");
        let launcher = FakeLauncher {
            exact_result: Err("not activatable".to_owned()),
            portal_result: Err("the portal refused the reveal request: 2".to_owned()),
            ..FakeLauncher::default()
        };

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Ok(FileRevealOutcome::ContainingFolder)
        );
        assert_eq!(
            launcher.exact_paths.borrow().as_slice(),
            std::slice::from_ref(&path)
        );
        assert_eq!(
            launcher.portal_paths.borrow().as_slice(),
            std::slice::from_ref(&path)
        );
        assert_eq!(
            launcher.folder_paths.borrow().as_slice(),
            [path.parent().expect("test parent").to_owned()]
        );
    }

    #[test]
    fn opening_a_fifo_for_the_portal_does_not_wait_for_a_writer() {
        let directory = tempfile::tempdir().expect("temporary reveal directory");
        let path = directory.path().join("stream.mkv");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("fifo path");
        assert_eq!(
            unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
            0,
            "could not create the test fifo"
        );

        let (finished, outcome) = mpsc::channel();
        let probe = path.clone();
        thread::spawn(move || {
            let _ = finished.send(open_for_portal(&probe).is_ok());
        });

        let opened = outcome
            .recv_timeout(Duration::from_secs(5))
            .expect("opening a fifo with no writer must not block the reveal");
        assert!(opened, "the fifo should still open for the portal");
    }

    #[test]
    fn a_silent_portal_cannot_hang_the_reveal() {
        let (finished, outcome) = mpsc::channel();
        thread::spawn(move || {
            let result = zbus::block_on(with_deadline(
                Duration::from_millis(50),
                std::future::pending::<Result<(), String>>(),
            ));
            let _ = finished.send(result);
        });

        let result = outcome
            .recv_timeout(Duration::from_secs(5))
            .expect("a portal that never answers must not hold the reveal open");
        assert!(result.is_err(), "unexpected success: {result:?}");
    }

    #[test]
    fn the_portal_answers_on_a_request_path_derived_from_our_unique_name() {
        assert_eq!(
            portal_request_path(":1.271", "okplayer_4213_0"),
            "/org/freedesktop/portal/desktop/request/1_271/okplayer_4213_0"
        );
    }

    /// Runs the production exchange against the mock portal, bounded so a broken
    /// exchange fails the test instead of hanging it.
    fn exchange_with_mock(bus: &PrivateBus, path: &Path) -> Result<(), String> {
        let file = open_for_portal(path).expect("portal test file");
        let client = bus.connect();
        zbus::block_on(with_deadline(Duration::from_secs(10), async {
            portal_open_directory(&client, &file).await
        }))
    }

    #[test]
    fn a_compliant_portal_completes_the_open_directory_exchange() {
        let bus = PrivateBus::start();
        let (_portal, calls) = serve_mock_portal(&bus, MockPortalAnswer::Respond(0));
        let (_directory, path) = existing_file("frame.png");

        assert_eq!(exchange_with_mock(&bus, &path), Ok(()));

        let calls = calls.lock().expect("mock portal call log");
        assert_eq!(calls.len(), 1, "OpenDirectory must be called exactly once");
        assert_eq!(calls[0].parent_window, "");
        assert!(
            calls[0].fd_is_open,
            "the portal must receive an open fd for the file"
        );
        assert!(
            calls[0]
                .handle_token
                .as_deref()
                .is_some_and(|token| token.starts_with("okplayer_")),
            "unexpected handle token: {:?}",
            calls[0].handle_token
        );
    }

    #[test]
    fn a_portal_that_refuses_the_request_reports_an_error() {
        let bus = PrivateBus::start();
        let (_portal, _calls) = serve_mock_portal(&bus, MockPortalAnswer::Respond(2));
        let (_directory, path) = existing_file("frame.png");

        let error =
            exchange_with_mock(&bus, &path).expect_err("a portal refusal must not read as success");
        assert!(error.contains("refused"), "unexpected error: {error}");
    }

    #[test]
    fn a_portal_answering_on_a_foreign_handle_fails_without_a_response() {
        let bus = PrivateBus::start();
        let (_portal, _calls) = serve_mock_portal(&bus, MockPortalAnswer::AnswerElsewhere);
        let (_directory, path) = existing_file("frame.png");

        let error = exchange_with_mock(&bus, &path)
            .expect_err("an ignored handle_token must not read as success");
        assert!(
            error.contains("instead of the requested handle"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn the_desktop_launcher_selects_the_exact_file_through_the_file_manager() {
        let bus = PrivateBus::start();
        let (_file_manager, calls) = serve_mock_file_manager(&bus);
        let (_directory, path) = existing_file("OK Player кадр #1.png");

        assert_eq!(
            reveal_file_with(
                &path,
                &DesktopFileRevealLauncher::on_bus(bus.address.as_str())
            ),
            Ok(FileRevealOutcome::ExactFile)
        );

        let calls = calls.lock().expect("mock file manager call log");
        assert_eq!(calls.len(), 1, "ShowItems must be called exactly once");
        let (uris, startup_id) = &calls[0];
        assert_eq!(uris.len(), 1, "only the saved file is shown: {uris:?}");
        assert_eq!(
            gtk::gio::File::for_uri(&uris[0]).path().as_deref(),
            Some(path.as_path()),
            "ShowItems must name the saved file itself, not its folder: {}",
            uris[0]
        );
        assert_eq!(startup_id, "");
    }

    #[test]
    fn a_running_file_manager_that_answers_late_is_not_asked_again_through_the_portal() {
        let bus = PrivateBus::start();
        let answer = Duration::from_millis(300);
        let (_file_manager, calls) =
            serve_slow_mock_file_manager(&bus, answer + Duration::from_millis(700));
        let (_portal, portal_calls) = serve_mock_portal(&bus, MockPortalAnswer::Respond(0));
        let (_directory, path) = existing_file("slow file manager.png");

        assert_eq!(
            reveal_file_with(
                &path,
                &DesktopFileRevealLauncher::on_bus(bus.address.as_str())
                    .with_timeouts(answer, Duration::from_secs(5))
            ),
            Ok(FileRevealOutcome::ExactFile),
            "a running file manager that is slow to answer still has the request"
        );
        assert_eq!(calls.lock().expect("mock file manager call log").len(), 1);
        assert!(
            portal_calls
                .lock()
                .expect("mock portal call log")
                .is_empty(),
            "the portal would ask the same file manager again and open a second window"
        );
    }

    #[test]
    fn a_file_manager_that_never_starts_falls_back_to_the_portal() {
        // Activation runs a process that never claims the name: a broken or hung file manager.
        let bus = PrivateBus::with_activatable(&[(FILE_MANAGER, "/bin/sleep 5")]);
        let (_portal, portal_calls) = serve_mock_portal(&bus, MockPortalAnswer::Respond(0));
        let (_directory, path) = existing_file("cold start.png");

        assert_eq!(
            reveal_file_with(
                &path,
                &DesktopFileRevealLauncher::on_bus(bus.address.as_str())
                    .with_timeouts(Duration::from_millis(300), Duration::from_millis(800))
            ),
            Ok(FileRevealOutcome::PortalDirectory)
        );
        assert_eq!(portal_calls.lock().expect("mock portal call log").len(), 1);
    }

    #[test]
    fn without_a_file_manager_the_desktop_launcher_falls_back_to_the_portal() {
        let bus = PrivateBus::start();
        let (_portal, portal_calls) = serve_mock_portal(&bus, MockPortalAnswer::Respond(0));
        let (_directory, path) = existing_file("frame.png");

        assert_eq!(
            reveal_file_with(
                &path,
                &DesktopFileRevealLauncher::on_bus(bus.address.as_str())
            ),
            Ok(FileRevealOutcome::PortalDirectory)
        );
        assert_eq!(
            portal_calls.lock().expect("mock portal call log").len(),
            1,
            "a bus without FileManager1 must reach the portal's OpenDirectory"
        );
    }

    #[test]
    fn missing_file_does_not_invoke_a_launcher() {
        let directory = tempfile::tempdir().expect("temporary reveal directory");
        let path = directory.path().join("removed.png");
        let launcher = FakeLauncher::default();

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Err(FileRevealError::MissingFile)
        );
        assert!(launcher.exact_paths.borrow().is_empty());
        assert!(launcher.portal_paths.borrow().is_empty());
        assert!(launcher.folder_paths.borrow().is_empty());
    }

    #[test]
    fn a_file_deleted_after_the_toast_appears_reports_a_missing_file() {
        let (_directory, path) = existing_file("frame with spaces.png");
        let launcher = FakeLauncher::default();
        assert_eq!(
            reveal_file_with(&path, &launcher),
            Ok(FileRevealOutcome::ExactFile)
        );

        fs::remove_file(&path).expect("delete the saved screenshot");

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Err(FileRevealError::MissingFile)
        );
        assert_eq!(
            launcher.exact_paths.borrow().len(),
            1,
            "a deleted screenshot must not reach a launcher a second time"
        );
    }

    #[test]
    fn launch_failure_is_reported_after_every_fallback() {
        let (_directory, path) = existing_file("frame.png");
        let launcher = FakeLauncher {
            exact_result: Err("not activatable".to_owned()),
            portal_result: Err("no portal".to_owned()),
            folder_result: Err("no handler".to_owned()),
            ..FakeLauncher::default()
        };

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Err(FileRevealError::LaunchFailed)
        );
    }

    #[test]
    fn non_utf8_paths_reach_the_launcher_without_lossy_conversion() {
        let name = OsString::from_vec(b"frame-\xff.png".to_vec());
        let (_directory, path) = existing_file(PathBuf::from(name));
        let launcher = FakeLauncher::default();

        assert_eq!(
            reveal_file_with(&path, &launcher),
            Ok(FileRevealOutcome::ExactFile)
        );
        assert_eq!(launcher.exact_paths.borrow().as_slice(), [path]);
    }

    #[test]
    fn launcher_uris_percent_encode_spaces_and_non_ascii_paths() {
        let uri = file_uri(Path::new("/screens/OK Player/кадр 01.png"));

        assert!(
            uri.starts_with("file:///screens/OK%20Player/"),
            "unexpected uri: {uri}"
        );
        assert!(!uri.contains(' '), "unexpected unescaped space: {uri}");
        assert!(
            !uri.contains('к'),
            "non-ASCII path segments must be percent-encoded: {uri}"
        );
        assert!(uri.ends_with("%2001.png"), "unexpected uri: {uri}");
    }

    #[test]
    fn launcher_uris_escape_reserved_characters_in_file_names() {
        let uri = file_uri(Path::new("/screens/a#b?c/frame&1.png"));

        assert!(!uri.contains('#'), "unexpected fragment marker: {uri}");
        assert!(!uri.contains('?'), "unexpected query marker: {uri}");
        assert!(uri.ends_with("/frame&1.png"), "unexpected uri: {uri}");
    }

    #[test]
    fn a_completion_for_the_displayed_toast_is_delivered() {
        let jobs = FileRevealJobs::default();
        let (_directory, path) = existing_file("frame.png");

        jobs.request_with(path, FileRevealPurpose::Screenshot, ImmediateLauncher)
            .expect("reveal started")
            .join()
            .expect("reveal worker");

        let delivered = jobs.drain();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].purpose(), FileRevealPurpose::Screenshot);
        assert_eq!(delivered[0].result, Ok(FileRevealOutcome::ExactFile));
    }

    #[test]
    fn a_stale_reveal_completion_cannot_replace_a_newer_toast() {
        let jobs = FileRevealJobs::default();
        let (_directory, path) = existing_file("frame-a.png");
        let (release, launcher) = gated();

        // The user reveals a screenshot; the launcher has not returned yet.
        let pending = jobs
            .request_with(path, FileRevealPurpose::Screenshot, launcher)
            .expect("reveal started");

        // A newer screenshot is saved and takes over the toast.
        jobs.invalidate();

        // The reveal finishes only now, after the toast it belonged to is gone.
        release.send(()).expect("release the pending reveal");
        pending.join().expect("stale reveal worker");

        assert!(
            jobs.drain().is_empty(),
            "a reveal started for a replaced toast must not produce feedback"
        );
    }

    #[test]
    fn a_newer_reveal_request_owns_the_feedback() {
        let jobs = FileRevealJobs::default();
        let (_first_directory, first) = existing_file("frame-a.png");
        let (_second_directory, second) = existing_file("frame-b.png");
        let (release, launcher) = gated();

        // The saved-path button starts a reveal that has not returned yet.
        let pending = jobs
            .request_with(first, FileRevealPurpose::Screenshot, launcher)
            .expect("reveal started");

        // The user then invokes the media-location command, without any toast change in between.
        jobs.request_with(second, FileRevealPurpose::MediaLocation, ImmediateLauncher)
            .expect("newer reveal started")
            .join()
            .expect("newer reveal worker");

        release.send(()).expect("release the pending reveal");
        pending.join().expect("stale reveal worker");

        let delivered = jobs.drain();
        assert_eq!(
            delivered.len(),
            1,
            "only the reveal the user started last may report back"
        );
        assert_eq!(delivered[0].purpose(), FileRevealPurpose::MediaLocation);
    }

    #[test]
    fn a_pending_reveal_is_awaited_until_it_reports_back() {
        let jobs = FileRevealJobs::default();
        let (_directory, path) = existing_file("frame.png");
        let (release, launcher) = gated();
        assert!(!jobs.is_awaiting());

        let pending = jobs
            .request_with(path, FileRevealPurpose::Screenshot, launcher)
            .expect("reveal started");
        assert!(
            jobs.is_awaiting(),
            "the toast must be held open while the reveal it offered is in flight"
        );
        assert!(jobs.drain().is_empty());
        assert!(jobs.is_awaiting(), "nothing reported back yet");

        release.send(()).expect("release the pending reveal");
        pending.join().expect("reveal worker");
        assert_eq!(jobs.drain().len(), 1);
        assert!(
            !jobs.is_awaiting(),
            "once the result is delivered the toast may hide again"
        );
    }

    #[test]
    fn an_invalidated_reveal_no_longer_holds_the_toast() {
        let jobs = FileRevealJobs::default();
        let (_directory, path) = existing_file("frame.png");
        let (release, launcher) = gated();

        let pending = jobs
            .request_with(path, FileRevealPurpose::Screenshot, launcher)
            .expect("reveal started");
        jobs.invalidate();
        assert!(!jobs.is_awaiting());

        release.send(()).expect("release the pending reveal");
        pending.join().expect("reveal worker");
    }

    #[test]
    fn reveal_workers_are_bounded_while_the_desktop_does_not_answer() {
        let jobs = FileRevealJobs::default();
        let (_directory, path) = existing_file("frame.png");
        let mut releases = Vec::new();
        let mut pending = Vec::new();

        // Every click starts a worker that the silent portal keeps alive.
        for _ in 0..MAX_IN_FLIGHT_REVEALS {
            let (release, launcher) = gated();
            releases.push(release);
            pending.push(
                jobs.request_with(path.clone(), FileRevealPurpose::Screenshot, launcher)
                    .expect("reveal under the bound starts"),
            );
            // A newer toast orphans it, as a fresh screenshot would.
            jobs.invalidate();
        }
        assert_eq!(jobs.in_flight(), MAX_IN_FLIGHT_REVEALS);

        let (_unused_release, launcher) = gated();
        assert!(
            jobs.request_with(path.clone(), FileRevealPurpose::Screenshot, launcher)
                .is_none(),
            "a request past the bound must not start another worker"
        );
        assert_eq!(jobs.in_flight(), MAX_IN_FLIGHT_REVEALS);
        assert!(!jobs.is_awaiting(), "a refused request awaits nothing");

        // One worker finishes and frees its slot, also releasing its bus connection and fd.
        releases.remove(0).send(()).expect("release one reveal");
        pending.remove(0).join().expect("released reveal worker");
        assert_eq!(jobs.in_flight(), MAX_IN_FLIGHT_REVEALS - 1);
        let started = jobs
            .request_with(path, FileRevealPurpose::Screenshot, ImmediateLauncher)
            .expect("a freed slot takes the next reveal");
        started.join().expect("reveal worker");

        for release in releases {
            release.send(()).expect("release the remaining reveals");
        }
        for worker in pending {
            worker.join().expect("remaining reveal worker");
        }
        assert_eq!(jobs.in_flight(), 0);
    }
}
