//! `okp_jellyfin_add_stream_protocol` as libmpv uses it, with a stand-in for the
//! engine and a small Jellyfin server on this computer.

use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

const ITEM: &str = "51d0a6ed629f4ef78fbe19b4c451952b";
const TOKEN: &str = "private-token";
const LENGTH: usize = 3_000_001;

type Open = unsafe extern "C" fn(*mut c_void, *mut c_char, *mut c_void) -> c_int;

/// Stands in for `mpv_handle`: remembers what was registered.
#[derive(Default)]
struct Engine {
    protocols: Vec<(String, Open)>,
}

/// Behaves like `mpv_stream_cb_add_ro`.
unsafe extern "C" fn add_read_only(
    mpv: *mut c_void,
    protocol: *const c_char,
    user_data: *mut c_void,
    open: Open,
) -> c_int {
    assert!(user_data.is_null());
    let engine = unsafe { &mut *mpv.cast::<Engine>() };
    let name = unsafe { CStr::from_ptr(protocol) }.to_str().unwrap();
    if engine.protocols.iter().any(|(known, _)| known == name) {
        return MPV_INVALID_PARAMETER;
    }
    engine.protocols.push((name.to_owned(), open));
    0
}

/// `mpv_stream_cb_info` as stream_cb.h declares it.
#[repr(C)]
struct Info {
    cookie: *mut c_void,
    read: Option<unsafe extern "C" fn(*mut c_void, *mut c_char, u64) -> i64>,
    seek: Option<unsafe extern "C" fn(*mut c_void, i64) -> i64>,
    size: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
    close: Option<unsafe extern "C" fn(*mut c_void)>,
    cancel: Option<unsafe extern "C" fn(*mut c_void)>,
}

/// An open stream; closes like libmpv does.
struct Stream(Info);

impl Stream {
    fn read(&self, count: usize) -> Result<Vec<u8>, i64> {
        let mut buffer = vec![0u8; count];
        let read = unsafe {
            self.0.read.unwrap()(self.0.cookie, buffer.as_mut_ptr().cast(), count as u64)
        };
        let read = usize::try_from(read).map_err(|_| read)?;
        buffer.truncate(read);
        Ok(buffer)
    }

    fn seek(&self, offset: i64) -> i64 {
        unsafe { self.0.seek.unwrap()(self.0.cookie, offset) }
    }

    fn size(&self) -> i64 {
        unsafe { self.0.size.unwrap()(self.0.cookie) }
    }

    fn cancel(&self) {
        unsafe { self.0.cancel.unwrap()(self.0.cookie) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { self.0.close.unwrap()(self.0.cookie) }
    }
}

impl Engine {
    fn attached() -> Self {
        let mut engine = Self::default();
        assert_eq!(engine.attach(), 0);
        engine
    }

    fn attach(&mut self) -> c_int {
        let mpv = ptr::from_mut(self).cast();
        unsafe { okp_jellyfin_add_stream_protocol(mpv, Some(add_read_only)) }
    }

    fn open(&self, location: &CStr) -> Result<Stream, c_int> {
        let mut info = Info {
            cookie: ptr::null_mut(),
            read: None,
            seek: None,
            size: None,
            close: None,
            cancel: None,
        };
        let open = self.protocols[0].1;
        let location = location.as_ptr().cast_mut();
        match unsafe { open(ptr::null_mut(), location, ptr::from_mut(&mut info).cast()) } {
            0 => Ok(Stream(info)),
            error => {
                assert!(info.cookie.is_null() && info.read.is_none());
                Err(error)
            }
        }
    }
}

fn film() -> Vec<u8> {
    (0..LENGTH).map(|at| (at % 251) as u8).collect()
}

struct Call {
    target: String,
    authorization: String,
}

/// Answers until it has seen the logout request.
fn server() -> (String, std::thread::JoinHandle<Vec<Call>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let film = film();
        let mut calls = Vec::new();
        loop {
            let (socket, _) = listener.accept().unwrap();
            let call = answer(&socket, &film);
            let last = call.target == "/Sessions/Logout";
            calls.push(call);
            if last {
                return calls;
            }
        }
    });
    (address, worker)
}

fn answer(mut socket: &TcpStream, film: &[u8]) -> Call {
    let mut input = BufReader::new(socket);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let target = line.split(' ').nth(1).unwrap().to_owned();
    let (mut length, mut range, mut authorization) = (0, None, String::new());
    loop {
        line.clear();
        input.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap(),
            "authorization" => authorization = value.to_owned(),
            "range" => {
                let (first, last) = value["bytes=".len()..].split_once('-').unwrap();
                range = Some((first.parse().unwrap(), last.parse().unwrap()));
            }
            _ => {}
        }
    }
    input.read_exact(&mut vec![0; length]).unwrap();

    let page = |value: Value| (200, String::new(), value.to_string().into_bytes());
    let (status, headers, body) = match (target.as_str(), range) {
        ("/Users/AuthenticateByName", _) => page(
            json!({"User": {"Name": "Ada", "Id": "00000000000000000000000000000001"},
                "ServerId": "00000000000000000000000000000321", "AccessToken": TOKEN}),
        ),
        ("/Sessions/Logout", _) => (204, String::new(), Vec::new()),
        (path, _) if path.starts_with("/MediaSegments/") => page(json!({"Items": [
            {"Type": "Intro", "StartTicks": 0, "EndTicks": 600_000_000}]})),
        (path, _) if path.contains("/PlaybackInfo") => page(json!({"MediaSources": [{
            "Id": "edition1", "Protocol": "File", "SupportsDirectPlay": true, "Container": "mkv"}]})),
        (path, _) if path.starts_with("/Items?") => {
            page(json!({"Items": [{"Id": ITEM, "Name": "A Night at Sea", "Type": "Movie"}]}))
        }
        (path, Some((first, last))) if path.starts_with("/Videos/") => {
            let last: usize = usize::min(last, film.len() - 1);
            let headers =
                format!("Content-Range: bytes {first}-{last}/{LENGTH}\r\nETag: \"e\"\r\n");
            (206, headers, film[first..=last].to_vec())
        }
        _ => (404, String::new(), Vec::new()),
    };
    // The reader may drop a long range early, for instance after a seek.
    let _ = write!(
        socket,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
        body.len()
    )
    .and_then(|()| socket.write_all(&body));
    Call {
        target,
        authorization,
    }
}

fn request(client: *mut OkpJellyfin, request: Value) -> Value {
    let request = CString::new(request.to_string()).unwrap();
    unsafe {
        let reply = okp_jellyfin_request(client, request.as_ptr());
        let value: Value = serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
        crate::okp_string_free(reply);
        assert!(value.get("error").is_none(), "{value}");
        value
    }
}

fn signed_in(server: &str) -> *mut OkpJellyfin {
    let client = okp_jellyfin_new();
    request(
        client,
        json!({"action": "login", "server": server, "username": "Ada", "password": "p"}),
    );
    request(client, json!({"action": "recent"}));
    client
}

fn play(client: *mut OkpJellyfin) -> CString {
    let reply = request(client, json!({"action": "play", "id": ITEM}));
    CString::new(reply["stream"].as_str().unwrap()).unwrap()
}

#[test]
fn an_engine_gets_the_protocol_once_and_null_is_refused() {
    let mut engine = Engine::default();
    let mpv = ptr::from_mut(&mut engine).cast();
    unsafe {
        for (mpv, add) in [
            (ptr::null_mut(), None),
            (mpv, None),
            (ptr::null_mut(), Some(add_read_only as _)),
        ] {
            assert_eq!(
                okp_jellyfin_add_stream_protocol(mpv, add),
                MPV_INVALID_PARAMETER
            );
        }
    }
    assert!(engine.protocols.is_empty());

    assert_eq!(engine.attach(), 0);
    assert_eq!(engine.protocols[0].0, "okpjellyfin");
    assert_eq!(engine.attach(), MPV_INVALID_PARAMETER, "mpv's own answer");
}

#[test]
fn a_location_nobody_granted_does_not_open() {
    let engine = Engine::attached();
    for location in [
        c"okpjellyfin://missing/Jellyfin.mkv",
        c"okpjellyfin://",
        c"https://example.org/film.mkv",
        c"\xff",
        c"",
    ] {
        assert_eq!(engine.open(location).err(), Some(-13));
    }
    let open = engine.protocols[0].1;
    let mut info = [0usize; 6];
    unsafe {
        assert_eq!(
            open(ptr::null_mut(), ptr::null_mut(), info.as_mut_ptr().cast()),
            -13
        );
        assert_eq!(
            open(ptr::null_mut(), c"".as_ptr().cast_mut(), ptr::null_mut()),
            -13
        );
    }
    assert_eq!(info, [0; 6]);
}

#[test]
fn a_granted_film_reads_seeks_and_opens_no_more_after_the_sign_out() {
    let (address, calls) = server();
    let client = signed_in(&address);
    let engine = Engine::attached();
    let location = play(client);
    let text = location.to_str().unwrap();
    for private in [TOKEN, ITEM, "edition1", address.as_str()] {
        assert!(!text.contains(private));
    }

    let film = film();
    let stream = engine.open(&location).ok().unwrap();
    assert_eq!(stream.size(), LENGTH as i64);
    let mut bytes = Vec::new();
    loop {
        let part = stream.read(65_536).unwrap();
        if part.is_empty() {
            break;
        }
        bytes.extend(part);
    }
    assert!(bytes == film, "{} of {LENGTH} bytes", bytes.len());

    assert_eq!(stream.seek(2_500_000), 2_500_000);
    assert_eq!(stream.read(16).unwrap(), film[2_500_000..2_500_016]);
    assert_eq!(stream.seek(-1), -20);
    assert_eq!(stream.seek(LENGTH as i64 + 1), -20);
    assert_eq!(stream.read(4).unwrap(), film[2_500_016..2_500_020]);

    stream.cancel();
    assert_eq!(stream.read(4), Err(-1));
    assert_eq!(stream.seek(0), -20);
    drop(stream);

    request(client, json!({"action": "logout"}));
    assert_eq!(engine.open(&location).err(), Some(-13));
    unsafe { okp_jellyfin_free(client) };
    let calls = calls.join().unwrap();
    let media: Vec<_> = calls
        .iter()
        .filter(|call| call.target.starts_with("/Videos/"))
        .collect();
    assert!(!media.is_empty());
    for call in media {
        assert!(call.authorization.contains(TOKEN));
        assert!(!call.target.contains(TOKEN));
    }
}

#[test]
fn signing_out_or_freeing_the_client_ends_its_streams() {
    let engine = Engine::attached();

    let (address, calls) = server();
    let client = signed_in(&address);
    let stream = engine.open(&play(client)).ok().unwrap();
    let unopened = play(client);
    assert_eq!(stream.read(8).unwrap(), film()[..8]);
    request(client, json!({"action": "logout"}));
    assert_eq!(stream.read(8), Err(-1), "even what is already in memory");
    assert_eq!(engine.open(&unopened).err(), Some(-13));
    drop(stream);
    unsafe { okp_jellyfin_free(client) };
    calls.join().unwrap();

    // The server thread waits for a logout that does not come; the process ends it.
    let (address, _calls) = server();
    let client = signed_in(&address);
    let stream = engine.open(&play(client)).ok().unwrap();
    let unopened = play(client);
    assert_eq!(stream.read(8).unwrap(), film()[..8]);
    unsafe { okp_jellyfin_free(client) };
    assert_eq!(stream.read(8), Err(-1));
    assert_eq!(engine.open(&unopened).err(), Some(-13));
}

/// One step of the queue between two starts, as the Windows shell asks for it.
fn queue_step(queue: *const crate::queue_resume::OkpQueueResume, step: Value) -> Value {
    let step = CString::new(step.to_string()).unwrap();
    unsafe {
        let reply = crate::queue_resume::okp_queue_resume_request(queue, step.as_ptr());
        assert!(!reply.is_null(), "the step was refused");
        let value = serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
        crate::okp_string_free(reply);
        value
    }
}

#[test]
fn a_film_whose_address_was_withdrawn_while_it_played_is_kept_for_the_next_start() {
    let folder = tempfile::tempdir().unwrap();
    let (address, calls) = server();
    let client = signed_in(&address);
    let policy = json!({"action": "visibility", "show_adult": true, "private_libraries": [],
        "viewing": {"directory": folder.path()}});
    request(client, policy.clone());
    request(client, json!({"action": "recent"}));
    let stream = play(client).into_string().unwrap();

    let queue = crate::queue_resume::okp_queue_resume_new();
    queue_step(
        queue,
        json!({"op": "launch", "configDir": folder.path(), "explicit": true,
            "private": false, "resume": true}),
    );
    queue_step(queue, json!({"op": "openedFilm", "stream": stream}));
    request(client, policy);
    queue_step(
        queue,
        json!({"op": "quit", "playing": true, "position": 40.0, "private": false,
            "resume": true, "graceMs": 40_000, "queue": {"items": [stream], "index": 0,
            "repeat": "off", "autoAdvance": true, "order": []}}),
    );
    queue_step(queue, json!({"op": "finish"}));
    let document = folder.path().join("queue-resume-jellyfin.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(document).unwrap()).unwrap();
    assert_eq!(saved["position"], 40.0);
    assert_eq!(saved["paths"][0]["jellyfin"]["edition"], "edition1");

    unsafe { crate::queue_resume::okp_queue_resume_free(queue) };
    request(client, json!({"action": "logout"}));
    unsafe { okp_jellyfin_free(client) };
    calls.join().unwrap();
}

#[test]
fn a_film_goes_on_under_a_new_policy_and_a_song_does_not() {
    assert!(!unsafe { okp_jellyfin_outlives_policy(ptr::null()) });
    for (location, goes_on) in [
        (c"okpjellyfin://open/Jellyfin.mkv", true),
        (c"okpjellyfin://open/Music.audio", false),
        (c"/films/film.mkv", false),
    ] {
        let said = unsafe { okp_jellyfin_outlives_policy(location.as_ptr()) };
        assert_eq!(said, goes_on, "{location:?}");
    }
}

#[test]
fn only_a_song_that_was_given_out_can_be_withdrawn() {
    assert!(!unsafe { okp_jellyfin_song_withdrawn(ptr::null()) });
    for (location, withdrawn) in [
        (c"okpjellyfin://gone/Music.audio", true),
        (c"okpjellyfin://gone/Jellyfin.mkv", false),
        (c"/music/song.flac", false),
    ] {
        let said = unsafe { okp_jellyfin_song_withdrawn(location.as_ptr()) };
        assert_eq!(said, withdrawn, "{location:?}");
    }
}

#[test]
fn the_button_of_the_titles_is_asked_for_with_the_address_that_plays() {
    let (address, calls) = server();
    let client = signed_in(&address);
    let location = play(client);
    let stream = Engine::attached().open(&location).unwrap();
    let ask =
        |at, pressed| unsafe { okp_jellyfin_skip_intro(location.as_ptr(), at, 1_400.0, pressed) };
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while ask(10.0, false) < 0.0 {
        assert!(std::time::Instant::now() < end, "the marks never came");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(ask(70.0, false), -1.0);
    assert_eq!(ask(10.0, true), 60.0);
    assert_eq!(ask(10.0, false), -1.0);
    let unknown = c"okpjellyfin://missing/Jellyfin.mkv";
    for location in [ptr::null(), unknown.as_ptr(), c"\xff".as_ptr()] {
        let none = unsafe { okp_jellyfin_skip_intro(location, 10.0, 1_400.0, false) };
        assert_eq!(none, -1.0);
    }
    drop(stream);
    assert_eq!(ask(10.0, false), -1.0);
    request(client, json!({"action": "logout"}));
    unsafe { okp_jellyfin_free(client) };
    let calls = calls.join().unwrap();
    let of_marks = calls
        .iter()
        .filter(|it| it.target.contains("MediaSegments"));
    assert_eq!(of_marks.count(), 1);
}
