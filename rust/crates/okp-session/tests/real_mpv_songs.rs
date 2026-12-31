//! #1762: a server that goes away in the middle of a song, with a real headless libmpv and a
//! loopback server of songs. The album player prepares the next song early, the queue does not.
mod common;

use common::{engine_lock, headless_config, wait_for};
use okp_core::jellyfin::Jellyfin;
use okp_mpv::{AlbumPlayer, AlbumState};
use okp_session::Session;
use okp_session::playlist::{PlaylistAction, RepeatMode};
use okp_session::protocol::{
    Command, EndReason, Event, MediaSource, SeekMode, SeekPrecision, Status,
};
use okp_session::repeat_round::SONG_BROKE_OFF;
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SECOND: usize = 48_000 * 4;
const WHOLE: usize = usize::MAX;

fn id(n: usize) -> String {
    format!("{n:032x}")
}

fn wav(seconds: usize) -> Vec<u8> {
    let data = (seconds * SECOND) as u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(48_000u32.to_le_bytes());
    out.extend((SECOND as u32).to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(44 + data as usize, 0);
    out
}

struct Host {
    files: Vec<Vec<u8>>,
    /// From this byte of each song on nothing comes, and the connection closes.
    walls: Vec<usize>,
    /// The server answers nobody.
    away: bool,
    /// The server gives no song any more.
    refuses: bool,
    /// Which song was read from where, without the look at its first byte.
    reads: Vec<(usize, usize)>,
}

struct Server {
    url: String,
    host: Arc<Mutex<Host>>,
}

impl Server {
    /// Songs of these lengths, and the second at which each one breaks off.
    fn start(songs: &[(usize, Option<f64>)]) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let wall = |at: &Option<f64>| at.map_or(WHOLE, |at| 44 + (at * SECOND as f64) as usize);
        let host = Arc::new(Mutex::new(Host {
            files: songs.iter().map(|(seconds, _)| wav(*seconds)).collect(),
            walls: songs.iter().map(|(_, at)| wall(at)).collect(),
            away: false,
            refuses: false,
            reads: Vec::new(),
        }));
        let me = Arc::clone(&host);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, me) = (stream.unwrap(), Arc::clone(&me));
                std::thread::spawn(move || answer(stream, &me));
            }
        });
        Self { url, host }
    }

    fn host(&self) -> MutexGuard<'_, Host> {
        self.host.lock().unwrap()
    }

    fn mend(&self) {
        let mut host = self.host();
        host.away = false;
        host.walls.fill(WHOLE);
    }

    /// How often the engine began to read this song.
    fn opened(&self, song: usize) -> usize {
        let reads = &self.host().reads;
        reads.iter().filter(|it| **it == (song, 0)).count()
    }

    /// Songs are numbered from 100 on.
    fn client(&self, dir: &Path) -> Jellyfin {
        let mut client = Jellyfin::default();
        for request in [
            json!({"action":"login","server":self.url,"username":"A","password":"p"}),
            json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[],
                "viewing":{"directory":dir},"private_session":false}),
            json!({"action":"children","root":id(1),"parent":id(1),"music":true}),
            json!({"action":"children","root":id(1),"parent":id(2),"music":true}),
        ] {
            let reply = client.request(request.to_string().as_bytes());
            assert!(reply["error"].is_null(), "{request}: {reply}");
        }
        client
    }
}

fn page(rows: Vec<Value>) -> Vec<u8> {
    json!({"TotalRecordCount":rows.len(),"Items":rows})
        .to_string()
        .into_bytes()
}

fn answer(mut stream: std::net::TcpStream, host: &Mutex<Host>) {
    let mut input = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let (mut length, mut range) = (0, (0, 0));
    for header in input.by_ref().lines() {
        let header = header.unwrap().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if let Some((first, last)) = header
            .strip_prefix("range: bytes=")
            .and_then(|value| value.split_once('-'))
        {
            range = (first.parse().unwrap(), last.parse::<usize>().unwrap());
        }
    }
    input.read_exact(&mut vec![0; length]).unwrap();
    let (mut status, mut extra, mut body, mut sends) = (200, String::new(), Vec::new(), WHOLE);
    {
        let mut host = host.lock().unwrap();
        if host.away {
            return;
        }
        let asks = line.to_ascii_lowercase();
        if line.contains("/stream?") {
            let song = (0..host.files.len())
                .find(|song| line.contains(&id(100 + song)))
                .unwrap();
            let (first, last) = range;
            if last > first {
                host.reads.push((song, first));
            }
            if host.refuses {
                status = 403;
            } else {
                status = 206;
                extra = format!(
                    "Content-Range: bytes {first}-{last}/{}\r\n",
                    host.files[song].len()
                );
                body = host.files[song][first..=last].to_vec();
                sends = host.walls[song].saturating_sub(first);
            }
        } else if line.contains("Authenticate") {
            let reply =
                json!({"User":{"Name":"A","Id":id(21)},"ServerId":id(22),"AccessToken":"t"});
            body = reply.to_string().into_bytes();
        } else if line.contains("PlaybackInfo") {
            let reply = json!({"MediaSources":[{"Id":id(9),"Container":"wav","Protocol":"File",
                "SupportsDirectPlay":true,
                "MediaStreams":[{"Type":"Audio","Codec":"pcm_s16le","Index":0}]}]});
            body = reply.to_string().into_bytes();
        } else if line.contains("Views") {
            body = page(vec![
                json!({"Id":id(1),"Name":"Studio","Type":"CollectionFolder","CollectionType":"music"}),
            ]);
        } else if asks.contains(&format!("parentid={}", id(1))) {
            body = page(vec![
                json!({"Id":id(2),"Name":"Dawn","Type":"MusicAlbum","ParentId":id(1)}),
            ]);
        } else {
            let song = |n| {
                json!({"Id":id(100 + n),"Name":format!("Song {n}"),"Type":"Audio",
                    "ParentId":id(2),"IndexNumber":n + 1})
            };
            body = page((0..host.files.len()).map(song).collect());
        }
    }
    let head = format!(
        "HTTP/1.1 {status} T\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    );
    let sent = stream.write_all(head.as_bytes());
    if sent.is_ok() {
        // The player can have left by now.
        let _ = stream.write_all(&body[..body.len().min(sends)]);
    }
}

/// The album player as a shell drives it: it looks every 0.15 s and prepares what it is asked for.
struct Album {
    server: Server,
    client: Jellyfin,
    player: AlbumPlayer,
    /// The songs that played, each time that one began.
    played: Vec<usize>,
    /// The successors that were handed over.
    prepared: Vec<usize>,
    _dir: tempfile::TempDir,
}

impl Album {
    fn plays(songs: &[(usize, Option<f64>)]) -> Self {
        let dir = unique_temp_dir("okp-songs");
        let server = Server::start(songs);
        let mut client = server.client(dir.path());
        let first = grant(&mut client, 0).unwrap();
        let player = AlbumPlayer::open(&first, 0, songs.len(), true, 50.0).unwrap();
        Self {
            server,
            client,
            player,
            played: Vec::new(),
            prepared: Vec::new(),
            _dir: dir,
        }
    }

    fn look(&mut self) -> AlbumState {
        let state = self.player.state().unwrap();
        assert!(!state.failed, "song {}", state.index);
        if self.played.last() != Some(&state.index) {
            self.played.push(state.index);
        }
        if let Some(next) = state.next
            && let Some(stream) = grant(&mut self.client, next)
            && self.player.append(next, &stream)
        {
            self.prepared.push(next);
        }
        state
    }

    fn until(&mut self, what: &str, reached: impl Fn(&AlbumState) -> bool) -> AlbumState {
        let since = Instant::now();
        loop {
            let state = self.look();
            if reached(&state) {
                return state;
            }
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// `wall`: from there on nothing came. The piece of the file that it cuts is not played.
    fn until_broken(&mut self, song: usize, wall: f64) -> f64 {
        let state = self.until("it says that it broke off", |it| it.broken || it.finished);
        assert!(state.broken && !state.finished && state.paused);
        assert_eq!((state.index, state.next), (song, None));
        let place = state.position.unwrap();
        assert!(
            (wall - 1.5..=wall).contains(&place),
            "{place}, not just before {wall}"
        );
        // It stays there.
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(100));
            let state = self.look();
            assert!(state.broken && state.index == song && state.position == Some(place));
        }
        place
    }

    fn retry(&mut self, song: usize) -> bool {
        grant(&mut self.client, song).is_some_and(|stream| self.player.retry(&stream))
    }
}

fn grant(client: &mut Jellyfin, song: usize) -> Option<String> {
    let request = json!({"action":"playmusic","root":id(1),"parent":id(2),"id":id(100 + song)});
    let reply = client.request(request.to_string().as_bytes());
    reply["stream"].as_str().map(str::to_owned)
}

#[test]
fn a_restored_album_opens_the_selected_song_paused_at_its_place() {
    let _lock = engine_lock();
    let dir = unique_temp_dir("okp-music-return");
    let server = Server::start(&[(5, None), (8, None)]);
    let mut client = server.client(dir.path());
    let stream = grant(&mut client, 1).unwrap();
    let mut player = AlbumPlayer::open_at(&stream, 1, 2, true, 50.0, Some(2.25)).unwrap();
    for _ in 0..100 {
        let state = player.state().unwrap();
        assert!(state.paused, "no audio before Play");
        assert_eq!(state.index, 1);
        if state.codec.is_some() && state.position.is_some_and(|time| (time - 2.25).abs() < 0.1) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("did not reach the parked place");
}

#[test]
fn a_song_of_an_album_waits_where_it_broke_off() {
    let _lock = engine_lock();
    let mut album = Album::plays(&[(9, Some(4.0)), (2, None)]);
    album.until("the next one is prepared", |it| it.next.is_none());
    assert_eq!(album.prepared, [1]);
    let first = album.until_broken(0, 4.0);
    // The server has not come back.
    album.server.host().away = true;
    assert!(!album.retry(0));
    assert!(album.look().broken);
    // It is back, and breaks off once more.
    album.server.host().away = false;
    album.server.host().walls[0] = 44 + 6 * SECOND;
    assert!(album.retry(0));
    let again = album.until("it goes on", |it| !it.broken && it.position > Some(0.0));
    assert!(
        again.position >= Some(first - 0.3) && !again.paused,
        "{:?}",
        again.position
    );
    let second = album.until_broken(0, 6.0);
    assert!(second > first + 1.0);
    // Where the listener has put it meanwhile.
    album.player.seek(7.0).unwrap();
    assert_eq!(album.look().position, Some(7.0));
    album.server.mend();
    assert!(album.retry(0));
    let again = album.until("it goes on", |it| !it.broken && it.position > Some(0.0));
    assert!(again.position >= Some(6.9), "{:?}", again.position);
    let end = album.until("the end of the album", |it| it.finished);
    assert!(!end.broken);
    assert_eq!(album.played, [0, 1]);
    assert_eq!(album.server.opened(1), 1, "the next one played once");
}

/// What was read before the break still plays, and the listener goes back in it.
#[test]
fn a_song_whose_server_came_back_in_time_plays_to_its_end() {
    let _lock = engine_lock();
    for back in [0.2, 1.0] {
        let mut album = Album::plays(&[(9, Some(4.0)), (2, None)]);
        // The engine reads far ahead, so that can be soon.
        let since = Instant::now();
        while album.prepared.is_empty()
            || album.player.queue().prepared().is_some()
            || album.look().position < Some(1.2)
        {
            assert!(!album.look().broken && since.elapsed() < Duration::from_secs(9));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(album.prepared, [1]);
        album.server.mend();
        album.player.seek(back).unwrap();
        // The engine can tell the old place once more.
        album.until("the seek has arrived", |it| {
            it.position.is_some_and(|at| at < back + 0.6)
        });
        album.until("the next one is there again", |it| {
            assert!(!it.broken && it.index == 0, "{back}");
            it.position > Some(2.0) && it.next.is_none()
        });
        assert_eq!(album.player.queue().prepared(), Some(1), "{back}");
        let end = album.until("the end of the album", |it| it.finished || it.broken);
        assert!(!end.broken, "{back}");
        assert_eq!(album.played, [0, 1]);
        assert_eq!(album.prepared, [1, 1]);
        assert_eq!(album.server.opened(1), 1);
    }
}

/// The bytes are gone at once then, and what was prepared would begin within milliseconds.
#[test]
fn a_seek_behind_the_break_does_not_start_the_next_song() {
    let _lock = engine_lock();
    for _ in 0..3 {
        let mut album = Album::plays(&[(9, Some(2.0)), (2, None)]);
        album.until("it plays, and the next one is there", |it| {
            it.next.is_none() && it.position > Some(0.2)
        });
        album.player.seek(7.0).unwrap();
        album.until("it broke off", |it| it.broken);
        assert_eq!(album.played, [0]);
        assert_eq!(album.server.opened(1), 0);
    }
}

#[test]
fn a_break_of_the_next_song_is_not_one_of_the_current() {
    let _lock = engine_lock();
    let mut album = Album::plays(&[(3, None), (4, Some(0.0))]);
    // The engine reads the second one while the first still plays.
    let state = album.until("the first one is through", |it| it.index == 1 || it.broken);
    assert_eq!(state.index, 1);
    let place = album.until_broken(1, 0.0);
    assert_eq!(place, 0.0);
    album.server.mend();
    assert!(album.retry(1));
    album.until("the end of the album", |it| it.finished);
    assert_eq!(album.played, [0, 1]);
}

#[test]
fn whole_songs_follow_each_other_without_a_wait() {
    let _lock = engine_lock();
    for seek in [None, Some(3.9)] {
        let mut album = Album::plays(&[(4, None), (2, None), (2, None)]);
        if let Some(to) = seek {
            album.until("the next one is there", |it| {
                it.next.is_none() && it.position > Some(0.2)
            });
            album.player.seek(to).unwrap();
        }
        let since = Instant::now();
        album.until("the second one", |it| it.index == 1);
        if seek.is_some() {
            assert!(since.elapsed() < Duration::from_millis(900));
        }
        let end = album.until("the end of the album", |it| it.finished || it.broken);
        assert!(!end.broken);
        assert_eq!(album.played, [0, 1, 2], "{seek:?}");
    }
}

/// That is no lost connection, and goes as before.
#[test]
fn a_song_that_the_server_refuses_is_no_break() {
    let _lock = engine_lock();
    let mut album = Album::plays(&[(9, None), (2, None)]);
    album.until("it plays, and the next one is there", |it| {
        it.next.is_none() && it.position > Some(0.2)
    });
    // What plays is read far ahead, so only a seek asks again.
    album.server.host().refuses = true;
    let client = &mut album.client;
    let closes = json!({"action":"logout"});
    assert!(client.request(closes.to_string().as_bytes())["error"].is_null());
    album.player.seek(8.0).unwrap();
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(3) {
        assert!(!album.player.state().unwrap().broken);
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Stop and another song close the player, and nobody looks at it any more.
#[test]
fn a_read_that_waits_does_not_keep_the_player() {
    let _lock = engine_lock();
    let mut album = Album::plays(&[(9, Some(2.0)), (2, None)]);
    album.until("it plays, and the next one is there", |it| {
        it.next.is_none() && it.position > Some(0.2)
    });
    album.player.seek(7.0).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let since = Instant::now();
    // As the shell does for its bar: the engine answers while a read waits.
    album.player.set_paused(true).unwrap();
    assert!(since.elapsed() < Duration::from_millis(300));
    let since = Instant::now();
    drop(album.player);
    assert!(since.elapsed() < Duration::from_millis(400));
}

struct Queue {
    server: Server,
    session: Session,
    songs: Vec<MediaSource>,
    failures: Vec<String>,
    /// The rows that were current, each time that one became it.
    rows: Vec<usize>,
    client: Jellyfin,
    _dir: tempfile::TempDir,
}

impl Queue {
    fn plays(songs: &[(usize, Option<f64>)], mode: RepeatMode) -> Self {
        let dir = unique_temp_dir("okp-song-queue");
        let server = Server::start(songs);
        let mut client = server.client(dir.path());
        let ids: Vec<_> = (0..songs.len()).map(|song| id(100 + song)).collect();
        let request = json!({"action":"queuemusic","root":id(1),"parent":id(2),"ids":ids});
        let reply = client.request(request.to_string().as_bytes());
        let songs: Vec<_> = reply["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| MediaSource::url(it.as_str().unwrap()))
            .collect();
        let session = Session::new(&headless_config(dir.path())).unwrap();
        for action in [
            PlaylistAction::Open {
                sources: songs.clone(),
                subtitles: Default::default(),
            },
            PlaylistAction::SetRepeat { mode },
        ] {
            session.dispatch(&Command::Playlist { action });
        }
        assert!(wait_for(|| session.snapshot().duration.is_some()));
        session.dispatch(&Command::SetPaused { paused: false });
        Self {
            server,
            session,
            songs,
            failures: Vec::new(),
            rows: Vec::new(),
            client,
            _dir: dir,
        }
    }

    fn look(&mut self) {
        for event in self.session.drain_events() {
            match event {
                Event::Error { message, .. } => self.failures.push(message),
                Event::FilmCutShort { .. } => panic!("it is no film"),
                _ => {}
            }
        }
        let source = self.session.snapshot().source;
        let row = self.songs.iter().position(|it| Some(it) == source.as_ref());
        if let Some(row) = row
            && self.rows.last() != Some(&row)
        {
            self.rows.push(row);
        }
    }

    fn until(&mut self, what: &str, reached: impl Fn(&Self) -> bool) {
        let since = Instant::now();
        while !reached(self) {
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(30));
            self.look();
        }
    }

    fn retry(&mut self) {
        self.failures.clear();
        // As the shell does while the row is still there.
        let action = PlaylistAction::Jump { index: 0 };
        self.session.dispatch(&Command::Playlist { action });
    }
}

#[test]
fn a_song_in_the_queue_that_broke_off_stays_and_goes_on_there() {
    let _lock = engine_lock();
    for mode in [RepeatMode::Off, RepeatMode::One, RepeatMode::All] {
        let mut queue = Queue::plays(&[(9, Some(4.0)), (2, None)], mode);
        queue.until("a card", |it| !it.failures.is_empty());
        std::thread::sleep(Duration::from_millis(500));
        queue.look();
        assert_eq!(queue.failures, [SONG_BROKE_OFF], "{mode:?}");
        assert_eq!(queue.rows, [0], "{mode:?}");
        let snapshot = queue.session.snapshot();
        assert_eq!(
            (snapshot.status, snapshot.end_reason),
            (Status::Ended, Some(EndReason::Error))
        );
        assert_eq!(queue.server.opened(0), 1, "{mode:?}: it goes round");
        // The server is still away.
        queue.server.host().away = true;
        queue.retry();
        queue.until("another card", |it| !it.failures.is_empty());
        queue.server.mend();
        queue.retry();
        let mut first = None;
        assert!(wait_for(|| {
            let snapshot = queue.session.snapshot();
            let plays = snapshot.status == Status::Playing;
            first = first.or(snapshot.time_pos.filter(|at| plays && *at > 0.0));
            first.is_some()
        }));
        let first = first.unwrap();
        assert!((2.4..4.3).contains(&first), "{mode:?}: {first}");
        if mode == RepeatMode::Off {
            queue.until("the next one, at its end", |it| {
                it.rows == [0, 1] && it.session.snapshot().status == Status::Ended
            });
            assert_eq!(queue.failures, Vec::<String>::new());
        }
    }
}

#[test]
fn whole_songs_of_the_queue_play_to_their_end() {
    let _lock = engine_lock();
    let mut queue = Queue::plays(&[(9, None), (1, None)], RepeatMode::Off);
    queue.until("it plays", |it| {
        it.session.snapshot().time_pos.is_some_and(|at| at > 0.2)
    });
    queue.session.dispatch(&Command::Seek {
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
        seconds: 8.9,
    });
    queue.until("the end of the last", |it| {
        it.rows == [0, 1] && it.session.snapshot().status == Status::Ended
    });
    assert_eq!(queue.failures, Vec::<String>::new());
    assert_eq!(queue.session.snapshot().end_reason, Some(EndReason::Eof));
}

/// The content policy is another one, so the album is not given any more. No connection was lost.
#[test]
fn a_song_that_the_policy_took_away_is_no_break() {
    let _lock = engine_lock();
    let mut queue = Queue::plays(&[(9, None), (1, None)], RepeatMode::Off);
    queue.until("it plays", |it| {
        it.session.snapshot().time_pos.is_some_and(|at| at > 0.2)
    });
    let policy = json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"private_session":true});
    let reply = queue.client.request(policy.to_string().as_bytes());
    assert!(reply["error"].is_null(), "{reply}");
    queue.session.dispatch(&Command::Seek {
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
        seconds: 8.0,
    });
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
        queue.look();
    }
    assert!(!queue.failures.iter().any(|it| it == SONG_BROKE_OFF));
}
