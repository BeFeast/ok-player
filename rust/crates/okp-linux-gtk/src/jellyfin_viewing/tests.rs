//! The place in a Jellyfin film, through the shell's own requests and queue, against a
//! loopback server that plays Jellyfin (#1584). No display is needed.

use super::*;
use crate::jellyfin_view::{overview_request, visibility_request};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const ID: &str = "51d0a6ed629f4ef78fbe19b4c451952b";
const LENGTH: u64 = 2_097_155;
const RUNTIME_TICKS: u64 = 72_000_000_000; // two hours
const WAIT: Duration = Duration::from_secs(60);

/// A Jellyfin server on the loopback that answers by route and writes down every request.
struct Server {
    url: String,
    heard: Arc<Mutex<Vec<Heard>>>,
    /// It cannot say anything about a film for a while.
    away: Arc<AtomicBool>,
    /// One `/Ancestors` check fails before the server answers again.
    ancestors_away_once: Arc<AtomicBool>,
    /// The account does not see the film any more.
    gone: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// One connection, for a test that fails: who asked for what, and what became of the answer. The
/// times count from the start of the server.
struct Heard {
    /// The port and the `DeviceId` of the client. Every sign-in of a player has its own.
    from: String,
    line: String,
    /// How long the request had been here before the server took it. A client that gave up at a
    /// limit of its own waited at least that long.
    waited: Duration,
    taken: Duration,
    answered: Option<Duration>,
    ended: Duration,
    /// The client had closed the connection before the answer began.
    left: bool,
    /// Why the client did not get the whole answer.
    lost: Option<std::io::Error>,
}

impl std::fmt::Display for Heard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { from, line, .. } = self;
        write!(f, "{line:?} of {from}: waited {:?}, ", self.waited)?;
        write!(f, "taken at {:?}, ", self.taken)?;
        match self.answered {
            Some(at) => write!(f, "answer began at {at:?}, ")?,
            None => write!(f, "no answer began, ")?,
        }
        write!(f, "ended at {:?}", self.ended)?;
        let Some(error) = &self.lost else {
            return Ok(());
        };
        let when = match (self.left, self.answered) {
            (true, _) => "before the answer began",
            (false, Some(_)) => "while it was answered",
            (false, None) => "before it had asked",
        };
        write!(f, ". LOST: the client closed it {when} ({error})")
    }
}

/// What the kernel knows of a connection: since when it has been waiting to be read, and whether the
/// other side has closed it.
fn tcp_info(stream: &TcpStream) -> (Duration, bool) {
    use std::os::fd::AsRawFd;
    const CLOSE: u8 = 7;
    const CLOSE_WAIT: u8 = 8;
    // SAFETY: plain numbers, and the kernel writes no more than `size` bytes of them.
    let (info, known) = unsafe {
        let mut info: libc::tcp_info = std::mem::zeroed();
        let mut size = size_of_val(&info) as libc::socklen_t;
        let known = libc::getsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            (&raw mut info).cast(),
            &mut size,
        );
        (info, known == 0)
    };
    assert!(known, "no TCP_INFO: {}", std::io::Error::last_os_error());
    let waited = Duration::from_millis(info.tcpi_last_data_recv.into());
    (waited, matches!(info.tcpi_state, CLOSE | CLOSE_WAIT))
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/jf/", listener.local_addr().unwrap());
        let heard = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let away = Arc::new(AtomicBool::new(false));
        let ancestors_away_once = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        let thread = {
            let (heard, stop) = (Arc::clone(&heard), Arc::clone(&stop));
            let (away, ancestors_away_once, gone) = (
                Arc::clone(&away),
                Arc::clone(&ancestors_away_once),
                Arc::clone(&gone),
            );
            let since = Instant::now();
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            let (away, gone) =
                                (away.load(Ordering::SeqCst), gone.load(Ordering::SeqCst));
                            heard.lock().unwrap().push(Heard {
                                from: stream.peer_addr().map_or(0, |it| it.port()).to_string(),
                                line: String::new(),
                                waited: Duration::ZERO,
                                taken: since.elapsed(),
                                answered: None,
                                ended: Duration::ZERO,
                                left: false,
                                lost: None,
                            });
                            let done =
                                answer(&stream, &heard, since, away, &ancestors_away_once, gone);
                            let mut heard = heard.lock().unwrap();
                            let last = heard.last_mut().unwrap();
                            (last.ended, last.lost) = (since.elapsed(), done.err());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("the test server failed: {e}"),
                    }
                }
            })
        };
        Self {
            url,
            heard,
            away,
            ancestors_away_once,
            gone,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<String> {
        let heard = self.heard.lock().unwrap();
        heard.iter().map(|it| it.line.clone()).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // A client may hang up as the last thing it does. Anything it still asked for afterwards it did
        // without that answer, so the test proves nothing.
        let heard = std::mem::take(&mut *self.heard.lock().unwrap());
        let told: String = heard.iter().map(|it| format!("\n  {it}")).collect();
        let lost = heard.iter().rev().skip(1).any(|it| it.lost.is_some());
        if std::thread::panicking() {
            eprintln!("what the test server heard:{told}");
        } else if lost {
            panic!("a client did not get its answer:{told}");
        }
    }
}

/// Of the connection that is being answered.
fn note(heard: &Mutex<Vec<Heard>>, what: impl FnOnce(&mut Heard)) {
    what(heard.lock().unwrap().last_mut().unwrap());
}

fn answer(
    mut stream: &TcpStream,
    heard: &Mutex<Vec<Heard>>,
    since: Instant,
    away: bool,
    ancestors_away_once: &AtomicBool,
    gone: bool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(WAIT))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
        if let Some((_, device)) = header.split_once("DeviceId=\"") {
            let device = device.split('"').next().unwrap_or_default();
            note(heard, |it| it.from = format!("{} ({device})", it.from));
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let line = line.trim_end().to_owned();
    let (waited, _) = tcp_info(stream);
    note(heard, |it| (it.line, it.waited) = (line.clone(), waited));
    let path = line.split(' ').nth(1).unwrap_or("");
    let route = path.split('?').next().unwrap_or("");
    let (status, headers, body): (u16, String, Vec<u8>) = if route.ends_with("/Videos/")
        || route.contains("/Videos/")
    {
        (
            206,
            format!("Content-Range: bytes 0-0/{LENGTH}\r\nETag: \"one\"\r\n"),
            vec![0],
        )
    } else if (away
        && (route.ends_with("/PlaybackInfo")
            || route.ends_with("/Items")
            || route.ends_with("/Ancestors")))
        || (route.ends_with("/Ancestors") && ancestors_away_once.swap(false, Ordering::SeqCst))
    {
        (503, String::new(), Vec::new())
    } else {
        let json = if route.ends_with("/Users/AuthenticateByName") {
            json!({"User":{"Id":"00000000-0000-0000-0000-000000000011","Name":"Viewer"},
                "ServerId":"00000000-0000-0000-0000-000000000801","AccessToken":"private-token"})
        } else if route.ends_with("/Users/Me") {
            json!({"Id":"00000000-0000-0000-0000-000000000011","Policy":{"EnableAllFolders":true}})
        } else if route.ends_with(&format!("/Items/{ID}/PlaybackInfo")) {
            json!({"MediaSources":[{"Id":"edit","Protocol":"File","SupportsDirectPlay":true,
                "Container":"mkv","RunTimeTicks":RUNTIME_TICKS,"Size":LENGTH}]})
        } else if route.ends_with("/Ancestors") {
            json!([{"Id":"0000000000000000000000000000f00d","Name":"Library",
                "Type":"CollectionFolder"}])
        } else if gone && route.ends_with("/Items") {
            json!({"Items":[],"TotalRecordCount":0})
        } else if route.ends_with("/UserItems/Resume") || route.ends_with("/Items") {
            // Nothing on the server knows the place: it is kept on this computer only.
            json!({"Items":[{"Id":ID,"Name":"A Night at Sea","Type":"Movie",
                "MediaSources":[{"Id":"edit","Protocol":"File","SupportsDirectPlay":true,
                    "Container":"mkv","RunTimeTicks":RUNTIME_TICKS,"Size":LENGTH}],
                "RunTimeTicks":RUNTIME_TICKS,"UserData":{"PlaybackPositionTicks":0,"Played":false}}],
                "TotalRecordCount":1})
        } else {
            json!({"Items":[]})
        };
        (200, String::new(), json.to_string().into_bytes())
    };
    let (_, left) = tcp_info(stream);
    note(heard, |it| {
        (it.answered, it.left) = (Some(since.elapsed()), left)
    });
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Content-Type: application/json\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

#[test]
fn a_lost_answer_is_told_with_who_and_when() {
    let server = Server::start();
    let address = server.url.split('/').nth(2).unwrap().to_owned();
    let ask = |mut stream: &TcpStream, path: &str| {
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nAuthorization: DeviceId=\"{path}\"\r\n\r\n"
        )
        .unwrap();
    };
    // The server answers one after the other, so the second waits for the first, and gives up.
    let first = TcpStream::connect(&address).unwrap();
    let second = TcpStream::connect(&address).unwrap();
    ask(&second, "/impatient");
    let port = second.local_addr().unwrap().port();
    std::thread::sleep(Duration::from_millis(300));
    drop(second);
    ask(&first, "/first");
    // It goes on, and the next one gets an answer.
    let mut third = TcpStream::connect(&address).unwrap();
    ask(&third, "/third");
    let mut reply = String::new();
    third.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    {
        let heard = server.heard.lock().unwrap();
        assert!(
            heard[1].waited >= Duration::from_millis(300),
            "{}",
            heard[1]
        );
        assert!(heard[0].lost.is_none() && heard[1].lost.is_some());
    }
    let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(server)));
    let told = *end.unwrap_err().downcast::<String>().unwrap();
    let asked = format!("\"GET /impatient HTTP/1.1\" of {port} (/impatient): waited ");
    assert!(told.contains(&asked), "{told}");
    let closed = "LOST: the client closed it before the answer began";
    assert_eq!(told.matches(closed).count(), 1, "{told}");
}

/// One start of the player: its own client, queue and main loop, the history in `folder`.
struct Player {
    context: glib::MainContext,
    queue: Rc<RequestQueue>,
    viewing: Rc<Viewing>,
    client: Client,
    notices: Rc<RefCell<Vec<String>>>,
    place: ViewingPlace,
    keeps: bool,
}

impl Player {
    fn start(server: &Server, folder: &Path, private: bool) -> Self {
        let context = glib::MainContext::new();
        let queue = Rc::new(RequestQueue::default());
        let viewing = Viewing::new(Rc::clone(&queue));
        let notices = Rc::new(RefCell::new(Vec::new()));
        {
            let notices = Rc::clone(&notices);
            viewing.set_notice(Rc::new(move |message: &str| {
                notices.borrow_mut().push(message.to_owned())
            }));
        }
        let mut player = Self {
            context,
            queue,
            viewing,
            client: Client::default(),
            notices,
            place: ViewingPlace {
                directory: folder.to_owned(),
                retention_days: 0,
            },
            keeps: false,
        };
        let login = player.ask(json!({"action":"login","server":server.url,
            "username":"Viewer","password":"a secret"}));
        assert!(login["user"].is_string(), "{login}");
        let policy = player.ask(visibility_request(true, private, Some(&player.place)));
        assert!(policy["error"].is_null(), "{policy}");
        player.keeps = keeps_places(&policy, private);
        // Home lists the film, as the shell's overview does after every sign-in.
        player.ask(overview_request(if private { "recent" } else { "resume" }));
        player
    }

    /// One request through the queue, waiting for its reply.
    fn ask(&self, request: Value) -> Value {
        let reply = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&reply);
        self.on_loop(|| {
            self.queue.push(
                Arc::clone(&self.client),
                &request,
                || true,
                move |value| {
                    *slot.borrow_mut() = Some(value);
                },
            );
        });
        self.settle();
        reply.take().expect("the request was answered")
    }

    fn on_loop<T>(&self, work: impl FnOnce() -> T) -> T {
        self.context.with_thread_default(work).unwrap()
    }

    /// Run the main loop until nothing is queued or on its way.
    fn settle(&self) {
        let deadline = Instant::now() + WAIT;
        self.on_loop(|| {
            loop {
                while self.context.iteration(false) {}
                if self.queue.is_idle() {
                    break;
                }
                assert!(Instant::now() < deadline, "the queue never emptied");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }

    /// Open the film as the library does: `play`, then follow the stream that started.
    fn play(&self, private: bool) -> (String, f64) {
        let reply = self.ask(json!({"action":"play","id":ID}));
        let stream = reply["stream"].as_str().expect("a stream").to_owned();
        let start = start_position(VideoStart::Resume(0.0), &reply, private);
        self.viewing
            .watch(Arc::clone(&self.client), &stream, private, self.keeps);
        (stream, start)
    }

    /// The film as a restored queue has it: a stream of a saved row, which no `play` opened.
    fn saved_film(&self) -> String {
        let profile =
            self.ask(visibility_request(true, false, Some(&self.place)))["playlistProfile"].clone();
        let batch = self.ask(json!({"action":"prepareplaylist","sources":[
            {"kind":"jellyfin","profile":profile,"item":ID,"edition":"edit"}]}));
        self.ask(json!({"action":"activateplaylist","batch":batch["playlistBatch"]}));
        batch["playlistStreams"][0]
            .as_str()
            .unwrap_or_else(|| panic!("a stream: {batch}"))
            .to_owned()
    }

    /// One engine poll, then whatever it sent.
    fn poll(&self, open: Option<&str>, position: f64, playing: bool, private: bool) {
        self.on_loop(|| {
            self.viewing.follow(
                open,
                Playhead::new(Some(position), Some(7200.0), playing),
                private,
            )
        });
        self.settle();
    }
}

fn no_report_reached_the_server(server: &Server) {
    let requests = server.requests();
    assert!(!requests.is_empty());
    for line in requests {
        // A report goes to the playing endpoints, after a read of the item's UserData.
        let reported = line.contains("/Sessions/Playing")
            || (line.contains("/UserItems/") && !line.contains("/UserItems/Resume"));
        assert!(!reported, "the server heard of the playback: {line}");
    }
}

#[test]
fn a_place_survives_a_stop_and_a_new_start_of_the_player() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        assert!(player.keeps, "the core keeps places for this account");
        let (stream, start) = player.play(false);
        assert_eq!(start, 0.0, "nothing was kept yet");
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(Some(&stream), 410.0, false, false); // paused
        player.poll(Some(&stream), 412.0, true, false);
        player.poll(Some(&stream), 1834.5, true, false);
        // Something else is opened: the film stops where it was.
        player.poll(Some("/films/other.mkv"), 3.0, true, false);
        assert_eq!(player.viewing.followed(), None);
        assert!(player.notices.borrow().is_empty(), "{:?}", player.notices);
    }
    let again = Player::start(&server, folder.path(), false);
    let (_, start) = again.play(false);
    assert_eq!(start, 1834.5, "the film goes on where it was left");
    no_report_reached_the_server(&server);
}

#[test]
fn closing_in_the_middle_of_a_film_saves_its_last_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        // Within the second after the checkpoint: nothing goes to the core yet.
        player.poll(Some(&stream), 401.25, true, false);
        let last = player.on_loop(|| player.viewing.finish());
        last.expect("the close saves the last place")
            .join()
            .unwrap();
        assert_eq!(player.viewing.followed(), None);
    }
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 401.25);
    no_report_reached_the_server(&server);
}

#[test]
fn a_private_session_keeps_nothing_even_when_switched_on_in_the_middle_of_a_film() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(Some(&stream), 400.0, false, false);
        // Private from here: what plays now is not kept, also after it is switched off.
        player.poll(Some(&stream), 900.0, true, true);
        player.poll(Some(&stream), 950.0, false, false);
        player.poll(None, 950.0, false, false);
        assert!(player.on_loop(|| player.viewing.finish()).is_none());
    }
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 400.0, "the place from before stays");

    // Signed in during a private session: the core opens no file at all.
    let private = tempfile::tempdir().unwrap();
    let guest = Player::start(&server, private.path(), true);
    assert!(!guest.keeps);
    let (stream, start) = guest.play(true);
    assert_eq!(start, 0.0);
    guest.poll(Some(&stream), 500.0, true, true);
    guest.poll(None, 500.0, false, true);
    assert!(guest.on_loop(|| guest.viewing.finish()).is_none());
    assert!(private.path().read_dir().unwrap().next().is_none());
    no_report_reached_the_server(&server);
}

#[test]
fn a_place_that_cannot_be_written_is_said_once_and_the_film_goes_on() {
    let server = Server::start();
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("state");
    std::fs::create_dir(&folder).unwrap();
    {
        let player = Player::start(&server, &folder, false);
        let (stream, _) = player.play(false);
        // The folder is gone for a while, like a network drive.
        let away = root.path().join("away");
        std::fs::rename(&folder, &away).unwrap();
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(Some(&stream), 405.0, false, false);
        player.poll(Some(&stream), 406.0, true, false);
        assert_eq!(player.notices.borrow().len(), 1, "{:?}", player.notices);
        assert_eq!(player.viewing.followed().as_deref(), Some(stream.as_str()));
        std::fs::rename(&away, &folder).unwrap();
        player.poll(Some(&stream), 2210.0, false, false); // a pause saves it
        player.poll(None, 2210.0, false, false);
        assert_eq!(player.notices.borrow().len(), 1, "{:?}", player.notices);
    }
    let again = Player::start(&server, &folder, false);
    assert_eq!(again.play(false).1, 2210.0);
}

#[test]
fn a_pause_while_the_server_is_away_does_not_end_a_film_of_a_restored_queue() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        let stream = player.saved_film();
        player
            .viewing
            .watch(Arc::clone(&player.client), &stream, false, player.keeps);
        server.away.store(true, Ordering::SeqCst);
        player.poll(Some(&stream), 400.0, true, false);
        assert_eq!(player.notices.borrow().len(), 1, "{:?}", player.notices);
        player.poll(Some(&stream), 401.0, false, false);
        assert_eq!(player.viewing.followed().as_deref(), Some(stream.as_str()));
        assert_eq!(player.notices.borrow().len(), 1, "{:?}", player.notices);

        server.away.store(false, Ordering::SeqCst);
        player.poll(Some(&stream), 402.0, true, false);
        player.poll(Some(&stream), 1500.0, true, false);
        player.poll(None, 1500.0, false, false);
        assert_eq!(player.notices.borrow().len(), 1, "{:?}", player.notices);
    }
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 1500.0);
}

#[test]
fn a_stream_the_core_does_not_know_is_let_go_without_a_word() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    // A stream the core never handed out, or does not any more.
    let stream = "okpjellyfin://00000000000000000000000000000000/Jellyfin.mkv";
    player
        .viewing
        .watch(Arc::clone(&player.client), stream, false, true);
    player.poll(Some(stream), 400.0, true, false);
    assert_eq!(player.viewing.followed(), None);
    assert!(player.viewing.has_refused(stream));
    player.poll(Some(stream), 405.0, false, false);
    assert!(player.notices.borrow().is_empty(), "{:?}", player.notices);
}

#[test]
fn clearing_the_history_clears_the_places() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(None, 400.0, false, false);
        let cleared = player.ask(json!({"action":"clearviewing"}));
        assert!(cleared["error"].is_null(), "{cleared}");
    }
    assert_eq!(
        Player::start(&server, folder.path(), false).play(false).1,
        0.0
    );

    // Signed out, the files of every account go; nothing else in the folder does.
    {
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(None, 400.0, false, false);
    }
    std::fs::write(folder.path().join("history.json"), b"{}").unwrap();
    let folder_path = Some(folder.path().to_owned());
    assert!(okp_core::jellyfin::places_cleared(folder_path, &[], false));
    let left: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("history.json")]);
    assert_eq!(
        Player::start(&server, folder.path(), false).play(false).1,
        0.0
    );
}

/// The old server hangs: its client stays locked, as in a request that gets no answer.
#[test]
fn a_new_sign_in_does_not_wait_for_the_server_of_the_account_that_was_left() {
    let context = glib::MainContext::new();
    let queue = Rc::new(RequestQueue::default());
    let answered = Rc::new(Cell::new(false));
    let old = Client::default();
    let hangs = old.lock().unwrap();
    context
        .with_thread_default(|| {
            queue.sign_out(Arc::clone(&old));
            let done = Rc::clone(&answered);
            queue.push(
                Client::default(),
                &overview_request("resume"),
                || true,
                move |_| done.set(true),
            );
            let deadline = Instant::now() + WAIT;
            while !answered.get() {
                context.iteration(false);
                assert!(
                    Instant::now() < deadline,
                    "the new account waits for the old"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        })
        .unwrap();
    drop(hangs);
}

#[test]
fn leaving_an_account_saves_the_place_and_drops_what_it_only_wanted_to_read() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    {
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(Some(&stream), 401.25, true, false);
        let read = Rc::new(Cell::new(false));
        player.on_loop(|| {
            let read = Rc::clone(&read);
            player.queue.push(
                Arc::clone(&player.client),
                &overview_request("resume"),
                || true,
                move |_| read.set(true),
            );
            player.viewing.stop(false);
            player.queue.sign_out(Arc::clone(&player.client));
        });
        player.settle();
        assert!(!read.get(), "nobody is left to see that reply");
    }
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 401.25);
    no_report_reached_the_server(&server);
}

#[test]
fn a_film_starts_where_the_core_says() {
    let listed = VideoStart::Resume(300.0);
    let verified = json!({"stream":"s","canResume":true,"resumeAt":1200.0});
    assert_eq!(start_position(listed, &verified, false), 1200.0);
    // Watched to the end here: the core says the beginning, the server's row does not count.
    let finished = json!({"stream":"s","canResume":true,"resumeAt":0.0});
    assert_eq!(start_position(listed, &finished, false), 0.0);
    // No place kept here (no account profile): the listed one, if the item may resume.
    let unkept = json!({"stream":"s","canResume":true});
    assert_eq!(start_position(listed, &unkept, false), 300.0);
    let edition = json!({"stream":"s","canResume":false});
    assert_eq!(start_position(listed, &edition, false), 0.0);
    assert_eq!(start_position(listed, &verified, true), 0.0);
    assert_eq!(start_position(VideoStart::Beginning, &verified, false), 0.0);
}

#[test]
fn a_chapter_that_was_chosen_wins_over_the_kept_place_also_in_a_private_session() {
    let verified = json!({"stream":"s","canResume":true,"resumeAt":1200.0});
    for private in [false, true] {
        let chapter = |at| start_position(VideoStart::Chapter(at), &verified, private);
        assert_eq!(chapter(14.5), 14.5);
        assert_eq!(chapter(0.0), 0.0);
    }
}

#[test]
fn a_playhead_the_core_cannot_take_is_no_sample() {
    assert_eq!(Playhead::new(None, Some(10.0), true), None);
    assert_eq!(Playhead::new(Some(1.0), None, true), None);
    assert_eq!(Playhead::new(Some(1.0), Some(0.0), true), None);
    assert_eq!(Playhead::new(Some(f64::NAN), Some(10.0), true), None);
    assert_eq!(Playhead::new(Some(-1.0), Some(10.0), true), None);
    assert_eq!(
        Playhead::new(Some(12.0), Some(10.0), false),
        Some(Playhead {
            position: 10.0,
            duration: 10.0,
            playing: false,
            seeking: None,
        })
    );
    assert_eq!(retention_days(-3), 0);
    assert_eq!(retention_days(30), 30);
}

impl Player {
    /// The viewer switches the content policy over what is `open`, as the library does it.
    fn new_policy(&self, open: Option<&str>) {
        self.on_loop(|| self.viewing.hold(open));
        let reply = self.ask(visibility_request(false, false, Some(&self.place)));
        assert!(keeps_places(&reply, false), "{reply}");
        self.viewing.go_on();
    }
}

/// #1606
#[test]
fn a_film_keeps_its_place_across_a_new_content_policy() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 1200.0, true, false);
    player.new_policy(Some(&stream));
    assert!(player.viewing.follows(&stream));
    player.poll(Some(&stream), 4800.0, true, false);
    player.poll(None, 0.0, false, false);
    assert!(player.notices.borrow().is_empty(), "{:?}", player.notices);
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 4800.0);
    no_report_reached_the_server(&server);
}

/// #1859: one failed `/Ancestors` check after a policy change tells the viewer at most once,
/// keeps following the film, and saves the next place once `/Ancestors` answers.
#[test]
fn a_film_stays_followed_when_ancestors_fails_once_after_a_new_content_policy() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 1200.0, true, false);
    player.new_policy(Some(&stream));
    server.ancestors_away_once.store(true, Ordering::SeqCst);
    player.poll(Some(&stream), 2400.0, true, false);
    assert!(!server.ancestors_away_once.load(Ordering::SeqCst));
    assert!(
        player.notices.borrow().len() <= 1,
        "{:?}",
        player.notices.borrow()
    );
    assert!(player.viewing.follows(&stream));
    player.poll(Some(&stream), 3600.0, false, false);
    assert!(player.viewing.follows(&stream));
    player.poll(Some(&stream), 4800.0, true, false);
    player.poll(None, 0.0, false, false);
    assert!(
        player.notices.borrow().len() <= 1,
        "{:?}",
        player.notices.borrow()
    );
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 4800.0);
    no_report_reached_the_server(&server);
}

/// #1606
#[test]
fn a_film_a_new_content_policy_hides_is_let_go_and_the_viewer_is_told_once() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 1200.0, true, false);
    // Seen up to here under the old policy, between two saves of the core.
    player.viewing.follow(
        Some(&stream),
        Playhead::new(Some(1205.0), Some(7200.0), true),
        false,
    );
    server.gone.store(true, Ordering::SeqCst);
    player.new_policy(Some(&stream));
    for at in [2400.0, 2401.0, 2402.0] {
        player.poll(Some(&stream), at, true, false);
    }
    assert_eq!(
        *player.notices.borrow(),
        ["Your place in this film is not kept from here on."]
    );
    assert!(player.viewing.has_refused(&stream));
    server.gone.store(false, Ordering::SeqCst);
    let again = Player::start(&server, folder.path(), false);
    assert_eq!(again.play(false).1, 1205.0);
}

/// The outage before it was said already. That the film is let go is something else.
#[test]
fn the_viewer_is_told_that_a_film_is_let_go_also_after_an_outage() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 1200.0, true, false);
    server.away.store(true, Ordering::SeqCst);
    player.new_policy(Some(&stream));
    player.poll(Some(&stream), 2400.0, true, false);
    assert_eq!(player.notices.borrow().len(), 1);
    server.away.store(false, Ordering::SeqCst);
    server.gone.store(true, Ordering::SeqCst);
    player.poll(Some(&stream), 2500.0, false, false);
    let notices = player.notices.borrow();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(
        notices[1],
        "Your place in this film is not kept from here on."
    );
}

#[test]
fn a_seek_counts_only_on_leaving_the_film_while_the_server_can_still_answer() {
    use okp_mpv::SeekUnderWay;
    let server = Server::start();
    for (leave, expected) in [
        ("close", 1900.0),
        ("switch", 1900.0),
        ("quit", 1900.0),
        ("late", 400.0),
        ("broken", 410.0),
        ("failed read", 400.0),
        ("arrived", 1899.0),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        player.poll(Some(&stream), 400.0, true, false);
        player.poll(Some(&stream), 400.0, false, false);
        if leave == "failed read" {
            // The fixture answers only the initial probe. A later range fails before
            // the engine has exhausted its buffer and called cut_short.
            let mut reader = okp_core::jellyfin::DirectStream::open(&stream).unwrap();
            assert!(reader.seek_to(1_048_576));
            assert!(reader.read_chunk(4096).is_err());
            assert!(okp_core::jellyfin::broke_off(&stream));
        }
        let mut since = Instant::now();
        if leave == "late" {
            since -= SeekUnderWay::ANSWERS_WITHIN;
        }
        let target = Playhead::from_clock(
            Some(1900.0),
            Some(7200.0),
            false,
            Some(SeekUnderWay::since(since)),
        );
        player.on_loop(|| player.viewing.follow(Some(&stream), target, false));
        player.settle();
        assert_eq!(
            player
                .viewing
                .tracking
                .borrow()
                .as_ref()
                .unwrap()
                .last
                .unwrap()
                .position,
            400.0
        );
        match leave {
            "quit" => player
                .on_loop(|| player.viewing.finish())
                .unwrap()
                .join()
                .unwrap(),
            "switch" => player.poll(Some("other"), 0.0, false, false),
            _ => {
                if leave == "broken" {
                    player.on_loop(|| player.viewing.cut_short(&stream, 410.0));
                } else if leave == "arrived" {
                    player.poll(Some(&stream), 1899.0, false, false);
                }
                player.poll(None, 0.0, false, false);
            }
        }
        drop(player);
        let again = Player::start(&server, folder.path(), false);
        assert_eq!(again.play(false).1, expected, "{leave}");
    }
}

#[test]
fn a_hung_request_cannot_cost_the_place_at_quit() {
    let server = Server::start();
    for (earlier, closed) in [(false, false), (true, false), (true, true)] {
        let folder = tempfile::tempdir().unwrap();
        let player = Player::start(&server, folder.path(), false);
        let (stream, _) = player.play(false);
        if earlier {
            player.poll(Some(&stream), 1800.0, true, false);
        }
        let hangs = player.client.lock().unwrap();
        let worker = player.on_loop(|| {
            player.viewing.follow(
                Some(&stream),
                Playhead::new(Some(1900.0), Some(7200.0), true),
                false,
            );
            if closed {
                player.viewing.stop(false);
            }
            player.viewing.finish().unwrap()
        });
        let deadline = Instant::now() + Duration::from_millis(1500);
        while !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let finished = worker.is_finished();
        let fresh = Player::start(&server, folder.path(), false);
        let place = fresh.play(false).1;
        drop(hangs);
        worker.join().unwrap();
        player.settle();
        assert_eq!(place, 1900.0, "earlier checkpoint: {earlier}");
        assert!(finished, "closing waited for the network");
    }
}

#[test]
fn closing_or_opening_another_file_keeps_a_recent_seek() {
    let server = Server::start();
    for (action, next) in [("close", None), ("switch", Some("/films/other.mkv"))] {
        for delay in [Duration::ZERO, Duration::from_millis(300)] {
            for attempt in 1..=4 {
                let folder = tempfile::tempdir().unwrap();
                let player = Player::start(&server, folder.path(), false);
                let (stream, _) = player.play(false);
                player.poll(Some(&stream), 400.0, true, false);
                player.poll(Some(&stream), 400.0, false, false);
                let target = Playhead::from_clock(
                    Some(1900.0),
                    Some(7200.0),
                    false,
                    Some(okp_mpv::SeekUnderWay::since(Instant::now())),
                );
                player.on_loop(|| player.viewing.follow(Some(&stream), target, false));
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                player.on_loop(|| player.viewing.follow(next, None, false));
                player.settle();
                drop(player);
                let actual = Player::start(&server, folder.path(), false).play(false).1;
                assert_eq!(
                    actual, 1900.0,
                    "{action}, delay {delay:?}, attempt {attempt}"
                );
                eprintln!("{action}, delay {delay:?}, attempt {attempt}: resumed at {actual}s");
            }
        }
    }
}

#[test]
fn a_seek_from_another_file_does_not_replace_the_saved_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 400.0, true, false);
    player.poll(Some(&stream), 400.0, false, false);
    let other_target = Playhead::from_clock(
        Some(1900.0),
        Some(7200.0),
        false,
        Some(okp_mpv::SeekUnderWay::since(Instant::now())),
    );
    player.on_loop(|| {
        player
            .viewing
            .follow(Some("/films/other.mkv"), other_target, false);
    });
    player.settle();
    drop(player);
    assert_eq!(
        Player::start(&server, folder.path(), false).play(false).1,
        400.0
    );
}
