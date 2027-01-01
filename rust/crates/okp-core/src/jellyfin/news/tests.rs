use super::*;
use crate::jellyfin::SignOut;
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use tungstenite::handshake::server::{Request, Response};

const SOON: Duration = Duration::from_secs(20);
const FILM: Uuid = Uuid::from_u128(0x100);
const OTHER: Uuid = Uuid::from_u128(0x101);

struct Desk {
    listener: TcpListener,
    server: Arc<Server>,
    news: News,
    sign_out: SignOut,
    /// What was read, as the shell would find it.
    changes: Receiver<Change>,
    grown: Receiver<Instant>,
    connection: Option<Connection>,
}

type Peer = WebSocket<TcpStream>;

impl Desk {
    /// `answers`: what each reading of a change ends with. After that all are good.
    fn new(answers: Vec<Result<bool, Failure>>) -> Self {
        Self::reading_for(answers, Duration::ZERO)
    }

    /// Each reading of a change takes so long.
    fn reading_for(answers: Vec<Result<bool, Failure>>, long: Duration) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}/jf", listener.local_addr().unwrap());
        let mut server = Server::new(&address).unwrap();
        server.authorize("private-token").unwrap();
        let sign_out = SignOut::default();
        server.term = sign_out.term(None);
        let server = Arc::new(server);
        let news = News::default();
        let (tell, changes) = channel();
        let (grow, grown) = channel();
        news.on_change(move || {
            let _ = grow.send(Instant::now());
        });
        let answers = Mutex::new(answers.into_iter());
        let read = Box::new(move |_: &Arc<Server>, change: &Change| {
            let copy = Change {
                added: change.added.clone(),
                updated: change.updated.clone(),
                removed: change.removed.clone(),
                folders: change.folders.clone(),
                compare: change.compare,
            };
            let _ = tell.send(copy);
            std::thread::sleep(long);
            lock(&answers).next().unwrap_or(Ok(true))
        });
        let connection = news.listen(&server, false, read);
        Self {
            listener,
            server,
            news,
            sign_out,
            changes,
            grown,
            connection,
        }
    }

    fn stream(&self) -> TcpStream {
        self.listener.set_nonblocking(true).unwrap();
        let end = Instant::now() + SOON;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(SOON)).unwrap();
                    return stream;
                }
                Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                Err(error) => panic!("nobody connected: {error}"),
            }
        }
    }

    #[expect(clippy::result_large_err, reason = "the callback of the library")]
    fn accept(&self) -> (Peer, String, String) {
        let (mut address, mut key) = (String::new(), String::new());
        let look = |request: &Request, response: Response| {
            address = request.uri().to_string();
            key = request.headers()["Authorization"]
                .to_str()
                .unwrap()
                .to_owned();
            Ok(response)
        };
        let peer = tungstenite::accept_hdr(self.stream(), look).unwrap();
        (peer, address, key)
    }

    fn change(&self) -> Change {
        self.changes.recv_timeout(SOON).unwrap()
    }

    fn quiet(&self) {
        let later = Duration::from_millis(1500);
        assert!(self.grown.recv_timeout(later).is_err());
    }
}

fn tell(peer: &mut Peer, name: &str, ids: &[Uuid]) {
    let ids: Vec<_> = ids.iter().map(|id| id.simple().to_string()).collect();
    let message = json!({"MessageType":"LibraryChanged","Data":{(name):ids}});
    peer.send(Message::text(message.to_string())).unwrap();
}

/// Until the player closes the connection.
fn hung_up(peer: &mut Peer) -> Duration {
    let begun = Instant::now();
    while peer.read().is_ok() {}
    begun.elapsed()
}

#[test]
fn a_new_film_is_told_within_two_seconds_and_the_key_is_not_in_the_address() {
    let desk = Desk::new(Vec::new());
    let (mut peer, address, key) = desk.accept();
    assert_eq!(address, "/jf/socket");
    assert!(key.starts_with("MediaBrowser ") && key.ends_with(r#"Token="private-token""#));
    let begun = Instant::now();
    tell(&mut peer, "ItemsAdded", &[FILM]);
    let grown = desk.grown.recv_timeout(SOON).unwrap();
    assert!(grown - begun < Duration::from_secs(2));
    assert_eq!(desk.news.number(), 1);
    let change = desk.change();
    assert!(change.added.contains(&FILM) && !change.compare);
}

#[test]
fn several_messages_in_a_row_are_one_change() {
    let desk = Desk::new(Vec::new());
    let (mut peer, ..) = desk.accept();
    tell(&mut peer, "ItemsAdded", &[FILM]);
    tell(&mut peer, "ItemsAdded", &[OTHER]);
    tell(&mut peer, "CollectionFolders", &[Uuid::from_u128(7)]);
    let change = desk.change();
    assert_eq!(change.added, HashSet::from([FILM, OTHER]));
    assert_eq!(change.folders, HashSet::from([Uuid::from_u128(7)]));
    desk.grown.recv_timeout(SOON).unwrap();
    desk.quiet();
    assert_eq!(desk.news.number(), 1);
}

#[test]
fn other_messages_and_an_empty_change_say_nothing() {
    let desk = Desk::new(Vec::new());
    let (mut peer, ..) = desk.accept();
    for text in [
        r#"{"MessageType":"UserDataChanged","Data":{"UserDataList":[{"ItemId":"1"}]}}"#,
        r#"{"MessageType":"LibraryChanged","Data":{"ItemsAdded":[],"IsEmpty":true}}"#,
        r#"{"MessageType":"LibraryChanged","Data":null}"#,
        "not a message",
    ] {
        peer.send(Message::text(text)).unwrap();
    }
    desk.quiet();
    assert_eq!(desk.news.number(), 0);
}

#[test]
fn the_server_is_answered_so_that_it_keeps_the_connection() {
    let desk = Desk::new(Vec::new());
    let (mut peer, ..) = desk.accept();
    peer.send(Message::text(
        r#"{"MessageType":"ForceKeepAlive","Data":2}"#,
    ))
    .unwrap();
    for _ in 0..2 {
        let text = peer.read().unwrap().into_text().unwrap();
        assert_eq!(text.as_str(), r#"{"MessageType":"KeepAlive"}"#);
    }
}

#[test]
fn what_was_missed_while_the_connection_was_lost_is_compared_once() {
    let desk = Desk::new(Vec::new());
    let (peer, ..) = desk.accept();
    drop(peer);
    let (_peer, ..) = desk.accept();
    assert_eq!(desk.change(), Change::everything());
    desk.grown.recv_timeout(SOON).unwrap();
    desk.quiet();
}

#[test]
fn a_change_that_could_not_be_read_is_not_told_and_is_read_again() {
    let desk = Desk::new(vec![Err(Failure::Unavailable), Ok(true)]);
    let (mut peer, ..) = desk.accept();
    tell(&mut peer, "ItemsAdded", &[FILM]);
    assert!(desk.change().added.contains(&FILM));
    assert_eq!(desk.news.number(), 0);
    assert!(desk.change().added.contains(&FILM));
    desk.grown.recv_timeout(SOON).unwrap();
    assert_eq!(desk.news.number(), 1);
}

#[test]
fn a_change_of_nothing_that_was_read_is_not_told() {
    let desk = Desk::new(vec![Ok(false)]);
    let (mut peer, ..) = desk.accept();
    tell(&mut peer, "ItemsUpdated", &[FILM]);
    desk.change();
    desk.quiet();
}

#[test]
fn a_sign_out_ends_the_connection_while_the_server_is_silent() {
    let desk = Desk::new(Vec::new());
    let (mut peer, ..) = desk.accept();
    let begun = Instant::now();
    desk.sign_out.now();
    assert!(begun.elapsed() < Duration::from_millis(200), "it waited");
    assert!(hung_up(&mut peer) < Duration::from_secs(1));
    assert!(desk.server.stopped());
    desk.quiet();
    assert!(desk.listener.accept().is_err(), "it connected again");
}

#[test]
fn a_connection_that_is_given_up_ends_at_once_also_in_its_handshake() {
    let mut desk = Desk::new(Vec::new());
    let mut stream = desk.stream(); // and no answer to the question
    let begun = Instant::now();
    desk.connection = None;
    assert!(begun.elapsed() < Duration::from_millis(200), "it waited");
    let mut rest = Vec::new();
    std::io::Read::read_to_end(&mut stream, &mut rest).unwrap();
    assert!(begun.elapsed() < Duration::from_secs(1));
    desk.quiet();
    assert!(desk.listener.accept().is_err(), "it connected again");
}

#[test]
fn a_server_without_the_connection_is_left_alone_until_the_network_is_another_one() {
    let desk = Desk::new(Vec::new());
    let refuse = |mut stream: TcpStream| {
        let mut question = [0; 2048];
        let _ = std::io::Read::read(&mut stream, &mut question).unwrap();
        let answer = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        std::io::Write::write_all(&mut stream, answer).unwrap();
    };
    refuse(desk.stream());
    std::thread::sleep(Duration::from_millis(2500));
    assert!(desk.listener.accept().is_err(), "it asked again so soon");
    let begun = Instant::now();
    desk.news.network_changed();
    let (_peer, ..) = desk.accept();
    assert!(begun.elapsed() < Duration::from_secs(1));
    assert_eq!(desk.change(), Change::everything());
}

#[test]
fn a_connection_from_before_the_network_changed_is_replaced() {
    let desk = Desk::new(Vec::new());
    let (mut old, ..) = desk.accept();
    desk.news.network_changed();
    assert!(hung_up(&mut old) < Duration::from_secs(1));
    let (_peer, ..) = desk.accept();
    assert_eq!(desk.change(), Change::everything());
}

#[test]
fn a_whole_library_at_once_is_compared_and_not_listed() {
    let mut change = Change::default();
    let many: Vec<_> = (1..=MANY as u128 + 1)
        .map(|id| Uuid::from_u128(id).simple().to_string())
        .collect();
    change.note(&json!({"ItemsAdded":many}));
    assert_eq!(change, Change::everything());
}

#[test]
fn the_server_is_answered_and_heard_while_a_long_change_is_read() {
    let desk = Desk::reading_for(Vec::new(), Duration::from_secs(5));
    let (mut peer, ..) = desk.accept();
    peer.send(Message::text(
        r#"{"MessageType":"ForceKeepAlive","Data":2}"#,
    ))
    .unwrap();
    tell(&mut peer, "ItemsAdded", &[FILM]);
    assert!(desk.change().added.contains(&FILM));
    for _ in 0..3 {
        let text = peer.read().unwrap().into_text().unwrap();
        assert_eq!(text.as_str(), r#"{"MessageType":"KeepAlive"}"#);
    }
    assert_eq!(desk.news.number(), 0, "it is still read");
    // What comes meanwhile is a change of its own.
    tell(&mut peer, "ItemsAdded", &[OTHER]);
    desk.grown.recv_timeout(SOON).unwrap();
    let next = desk.change();
    assert!(next.added.contains(&OTHER) && !next.added.contains(&FILM));
    desk.grown.recv_timeout(SOON).unwrap();
}

#[test]
fn a_reading_that_nobody_waits_for_asks_nothing_more() {
    for ends in [(|desk: &Desk| desk.news.rest(true)) as fn(&Desk), |desk| {
        desk.news.network_changed()
    }] {
        let mut desk = Desk::new(Vec::new());
        desk.connection = None;
        let (tell, told) = channel();
        let read = move |_: &Arc<Server>, _: &Change| {
            let _ = tell.send(true);
            let end = Instant::now() + SOON;
            while super::super::server::is_wanted() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = tell.send(super::super::server::is_wanted());
            Ok(true)
        };
        desk.connection = desk.news.listen(&desk.server, true, Box::new(read));
        // The first line of the desk may have connected as well: it says nothing.
        let mut peers = vec![desk.accept().0];
        while told.recv_timeout(Duration::from_millis(500)).is_err() {
            peers.push(desk.accept().0);
        }
        ends(&desk);
        assert_eq!(told.recv_timeout(Duration::from_secs(2)), Ok(false));
        assert_eq!(desk.news.number(), 0, "what it read is not told");
    }
}

#[test]
fn nobody_asks_on_for_a_reading_that_was_given_up_and_neither_do_its_helpers() {
    use super::super::{server, visibility::Visibility};
    let desk = Desk::new(Vec::new());
    let (_peer, ..) = desk.accept();
    server::while_wanted(Arc::new(|| false), || {
        assert!(desk.server.get("/Items", &[]).is_err());
        assert!(desk.server.get_short("/Items", &[]).is_err());
        assert!(desk.server.ancestors(FILM).is_err());
        let helpers = |_, _: &AtomicBool| match server::is_wanted() {
            true => Err(Failure::InvalidRequest),
            false => Ok(()),
        };
        assert!(Visibility::probe_parallel(&[FILM, OTHER], || true, helpers).is_ok());
    });
    desk.listener.set_nonblocking(true).unwrap();
    assert!(desk.listener.accept().is_err(), "it asked");
}
