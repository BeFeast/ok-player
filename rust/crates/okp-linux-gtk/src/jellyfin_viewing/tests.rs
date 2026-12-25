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
    lines: Arc<Mutex<Vec<String>>>,
    /// It cannot say anything about a film for a while.
    away: Arc<AtomicBool>,
    /// The account does not see the film any more.
    gone: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/jf/", listener.local_addr().unwrap());
        let lines = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let away = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        let thread = {
            let (lines, stop) = (Arc::clone(&lines), Arc::clone(&stop));
            let (away, gone) = (Arc::clone(&away), Arc::clone(&gone));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            let (away, gone) =
                                (away.load(Ordering::SeqCst), gone.load(Ordering::SeqCst));
                            answer(&stream, &lines, away, gone);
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
            lines,
            away,
            gone,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn answer(mut stream: &TcpStream, lines: &Mutex<Vec<String>>, away: bool, gone: bool) {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let line = line.trim_end().to_owned();
    lines.lock().unwrap().push(line.clone());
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
    } else if away && (route.ends_with("/PlaybackInfo") || route.ends_with("/Items")) {
        (503, String::new(), Vec::new())
    } else {
        let json = if route.ends_with("/Users/AuthenticateByName") {
            json!({"User":{"Id":"00000000-0000-0000-0000-000000000011","Name":"Viewer"},
                "ServerId":"00000000-0000-0000-0000-000000000801","AccessToken":"private-token"})
        } else if route.ends_with(&format!("/Items/{ID}/PlaybackInfo")) {
            json!({"MediaSources":[{"Id":"edit","Protocol":"File","SupportsDirectPlay":true,
                "Container":"mkv","RunTimeTicks":RUNTIME_TICKS,"Size":LENGTH}]})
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
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Content-Type: application/json\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(&body).unwrap();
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
    let hangs = old.core.lock().unwrap();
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
            playing: false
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
    assert!(player.notices.borrow().is_empty());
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

/// #1661: a request that gets no answer holds the client, and the places come to the disk
/// beside it.
impl Player {
    /// Another request asks a server that says nothing, until the returned lock is gone.
    fn hangs<'a>(&self, core: &'a Mutex<Jellyfin>) -> MutexGuard<'a, Jellyfin> {
        let hangs = core.lock().unwrap();
        self.on_loop(|| self.asks("resume", |_| ()));
        self.until("the request is sent", || self.queue.running.get());
        hangs
    }

    fn asks(&self, shelf: &str, done: impl FnOnce(Value) + 'static) {
        let client = Arc::clone(&self.client);
        self.queue
            .push(client, &overview_request(shelf), || true, done);
    }

    /// The film plays at `at`, and the main loop does nothing more.
    fn plays(&self, stream: &str, at: f64) {
        self.viewing.follow(
            Some(stream),
            Playhead::new(Some(at), Some(7200.0), true),
            false,
        );
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        self.on_loop(|| {
            while !done() {
                assert!(Instant::now() < deadline, "never happened: {what}");
                self.context.iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }
}

fn ends(what: &str, thread: &JoinHandle<()>) {
    let deadline = Instant::now() + WAIT;
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "waits for the server: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Where the film starts in a player that is started anew.
fn starts_at(server: &Server, folder: &Path) -> f64 {
    Player::start(server, folder, false).play(false).1
}

#[test]
fn closing_beside_a_request_that_hangs_saves_the_last_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 400.0, true, false);
    let core = Arc::clone(&player.client.core);
    let hangs = player.hangs(&core);
    player.on_loop(|| player.plays(&stream, 1834.5));
    let last = player.on_loop(|| player.viewing.finish()).unwrap();
    ends("the last place", &last);
    assert_eq!(starts_at(&server, folder.path()), 1834.5);
    drop(hangs);
}

/// The main loop had no time for the first sample, and only that one says that the film played.
#[test]
fn closing_takes_the_samples_along_that_have_not_been_looked_at() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    let core = Arc::clone(&player.client.core);
    let hangs = player.hangs(&core);
    let last = player.on_loop(|| {
        player.plays(&stream, 1834.5);
        player.viewing.finish()
    });
    ends("the last place", &last.unwrap());
    assert_eq!(starts_at(&server, folder.path()), 1834.5);
    drop(hangs);
}

#[test]
fn a_film_that_stopped_just_before_the_player_closes_keeps_its_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 400.0, true, false);
    player.poll(Some(&stream), 401.25, true, false);
    let last = player.on_loop(|| {
        player.viewing.stop(false);
        player.viewing.finish()
    });
    ends(
        "the stop",
        &last.expect("the stop is taken along by the close"),
    );
    assert_eq!(starts_at(&server, folder.path()), 401.25);
}

#[test]
fn leaving_an_account_behind_a_request_that_hangs_saves_the_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 400.0, true, false);
    player.poll(Some(&stream), 401.25, true, false);
    let core = Arc::clone(&player.client.core);
    let hangs = player.hangs(&core);
    let saved = Rc::new(Cell::new(false));
    let read = Rc::new(Cell::new(false));
    player.viewing.set_on_stopped({
        let saved = Rc::clone(&saved);
        Rc::new(move || saved.set(true))
    });
    player.on_loop(|| {
        let read = Rc::clone(&read);
        player.asks("history", move |_| read.set(true));
        player.viewing.stop(false);
        player.queue.sign_out(Arc::clone(&player.client));
    });
    player.until("the place is saved", || saved.get());
    assert_eq!(starts_at(&server, folder.path()), 401.25);
    assert!(!player.queue.is_idle(), "the other request did not hang");
    drop(hangs);
    player.settle();
    assert!(!read.get(), "nobody is left to see that reply");
    no_report_reached_the_server(&server);
}

/// What the viewer does with a place that is on its way: before the lane has looked at it, or
/// when it is past the lane and waits for the server.
#[test]
fn a_place_on_its_way_is_dropped_by_a_private_session_and_by_a_clearing() {
    let drops: [fn(&Player); 2] = [
        |player| player.viewing.follow(None, None, true),
        |player| player.viewing.places_cleared(),
    ];
    for past_the_lane in [false, true] {
        for (which, drops) in drops.iter().enumerate() {
            let server = Server::start();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::start(&server, folder.path(), false);
            let stream = if past_the_lane {
                player.saved_film() // the server is asked about it before its first place
            } else {
                player.play(false).0
            };
            let client = Arc::clone(&player.client);
            player.viewing.watch(client, &stream, false, player.keeps);
            let core = Arc::clone(&player.client.core);
            let hangs = player.hangs(&core);
            player.on_loop(|| player.plays(&stream, 1834.5));
            if past_the_lane {
                player.until("the sample has passed", || {
                    player.queue.jobs.borrow().len() == 2
                });
            }
            let last = player.on_loop(|| {
                drops(&player);
                player.viewing.finish()
            });
            assert!(last.is_none(), "{which}, past the lane: {past_the_lane}");
            drop(hangs);
            player.settle();
            let mut kept = folder.path().read_dir().unwrap();
            assert!(kept.next().is_none(), "{which}: {past_the_lane}");
        }
    }
}

/// The new policy hides the film, and nobody has answered yet. The last place goes behind it.
#[test]
fn closing_behind_a_policy_that_hides_the_film_keeps_no_later_place() {
    let server = Server::start();
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&server, folder.path(), false);
    let (stream, _) = player.play(false);
    player.poll(Some(&stream), 1200.0, true, false);
    server.gone.store(true, Ordering::SeqCst);
    let last = player.on_loop(|| {
        player.viewing.hold(Some(&stream));
        player.queue.push(
            Arc::clone(&player.client),
            &visibility_request(false, false, Some(&player.place)),
            || true,
            |_| (),
        );
        player.viewing.follow(
            Some(&stream),
            Playhead::new(Some(4800.0), Some(7200.0), true),
            false,
        );
        player.viewing.finish()
    });
    ends("the last place", &last.unwrap());
    server.gone.store(false, Ordering::SeqCst);
    assert_eq!(starts_at(&server, folder.path()), 1200.0);
}

/// Nothing in this shell asks for a consent so far. The queue has to be ready for one.
#[test]
fn a_consent_that_is_taken_back_just_before_the_end_is_not_lost() {
    for signs_out in [false, true] {
        let server = Server::start();
        let folder = tempfile::tempdir().unwrap();
        let shares = |player: &Player| {
            player.ask(visibility_request(true, false, Some(&player.place)))["sync"].clone()
        };
        let player = Player::start(&server, folder.path(), false);
        let agreed = player.ask(json!({"action":"consent","enabled":true}));
        assert_eq!(agreed["sync"], true, "{agreed}");
        assert_eq!(shares(&player), true);
        let core = Arc::clone(&player.client.core);
        let hangs = player.hangs(&core);
        let last = player.on_loop(|| {
            player.queue.push(
                Arc::clone(&player.client),
                &json!({"action":"consent","enabled":false}),
                || true,
                |_| (),
            );
            if signs_out {
                player.queue.sign_out(Arc::clone(&player.client));
            }
            player.viewing.finish()
        });
        ends("the consent", &last.expect("it is taken along"));
        let again = Player::start(&server, folder.path(), false);
        assert_eq!(shares(&again), false, "signs out: {signs_out}");
        drop(hangs);
    }
}
